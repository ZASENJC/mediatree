//! tar / tar.gz 解包（DIFF-055、DIFF-066）。zip 见 [`zip`]。
//!
//! 归档内容不可信。解包分两遍：第一遍只检查，全部通过后第二遍才写入，
//! 并核对每个成员与第一遍看到的一致。链接和设备一律拒绝，磁盘上没有链接，后面的成员就无从穿越。

pub(crate) mod zip;

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use flate2::read::GzDecoder;
use rustix::fs::Mode;

use crate::path::{PathError, Root};
use crate::write::replace;

/// 解析器交出一个成员之前最多能读的字节：头部、长文件名与 PAX 扩展。它们会整个进入内存。
const MAX_MEMBER_METADATA: u64 = 1024 * 1024;

/// 每个成员头部与填充的平均额度，用来限定整个归档的元数据总量。
const AVERAGE_METADATA: u64 = 4 * 1024;

/// 归档被拒绝的原因。
#[derive(Debug)]
pub enum ArchiveError {
    /// 不是目录或普通文件。`target` 是链接指向的位置。
    ForbiddenMemberType {
        name: String,
        kind: &'static str,
        target: Option<PathBuf>,
    },
    /// 成员名含 `..` 或是绝对路径。
    PathEscape {
        name: String,
        source: PathError,
    },
    /// 目标目录里已有指向外部的链接。
    SymlinkEscape {
        name: String,
        resolved: PathBuf,
    },
    TooManyMembers {
        limit: usize,
    },
    TooLarge {
        name: String,
        total: u64,
        limit: u64,
    },
    /// 头部或扩展元数据过多。
    MetadataTooLarge,
    /// 两个成员同名，或只有大小写不同。
    Duplicate,
    Encrypted {
        name: String,
    },
    /// 不是完整、前后一致的 zip。
    InvalidZip(String),
    /// 两遍读到的内容不同。已写入的文件不能使用。
    Changed,
    Io(io::Error),
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForbiddenMemberType { name, kind, target } => {
                write!(formatter, "archive member {name:?} is a {kind}")?;
                if let Some(target) = target {
                    write!(formatter, " pointing at {}", target.display())?;
                }
                write!(formatter, "; links and devices are not allowed")
            }
            Self::PathEscape { name, source } => {
                write!(
                    formatter,
                    "archive member {name:?} is not a safe path: {source}"
                )
            }
            Self::SymlinkEscape { name, resolved } => write!(
                formatter,
                "archive member {name:?} would be written to {}, outside the target directory",
                resolved.display()
            ),
            Self::TooManyMembers { limit } => {
                write!(formatter, "archive has more than the {limit} member limit")
            }
            Self::TooLarge { name, total, limit } => write!(
                formatter,
                "archive exceeds the {limit} byte limit at member {name:?} ({total} bytes)"
            ),
            Self::MetadataTooLarge => write!(formatter, "archive has too much member metadata"),
            Self::Duplicate => write!(formatter, "archive has two members with the same name"),
            Self::Encrypted { name } => write!(formatter, "archive member {name:?} is encrypted"),
            Self::InvalidZip(reason) => write!(formatter, "not a valid zip archive: {reason}"),
            Self::Changed => write!(
                formatter,
                "the archive changed while it was being extracted"
            ),
            Self::Io(error) => write!(formatter, "cannot read the archive: {error}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<io::Error> for ArchiveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// 解包上限（DIFF-066）。大小按解压后实际写入的字节计算。
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 成员数，含目录。
    pub max_members: usize,
    pub max_total_bytes: u64,
    pub max_member_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_members: 100_000,
            max_total_bytes: 2 * 1024 * 1024 * 1024,
            max_member_bytes: 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExtractReport {
    pub files: usize,
    pub directories: usize,
    pub bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct Member {
    name: String,
    is_directory: bool,
    /// 解析器实际会交出的字节数。PAX 扩展可以让它不同于头部里的大小。
    size: u64,
    executable: bool,
}

/// 解包归档文件。文件只打开一次。
///
/// 返回错误时 `root` 里可能留有部分文件，所以应解到临时目录，成功后再改名启用。
pub fn extract_file(
    archive: impl AsRef<Path>,
    root: &Root,
    limits: Limits,
) -> Result<ExtractReport, ArchiveError> {
    extract_archive(&mut File::open(archive)?, root, limits)
}

/// 从已打开的归档解包。调用方校验过摘要时，传入同一个句柄可以保证解的就是那份内容。
pub fn extract_archive<R: Read + Seek>(
    source: &mut R,
    root: &Root,
    limits: Limits,
) -> Result<ExtractReport, ArchiveError> {
    let mut plan = Vec::new();
    read_members(source, limits, |member, _| {
        destination(root, &member)?;
        plan.push(member);
        Ok(())
    })?;

    let mut report = ExtractReport::default();
    let mut planned = plan.iter();
    read_members(source, limits, |member, data| {
        if planned.next() != Some(&member) {
            return Err(ArchiveError::Changed);
        }
        write_member(root, &member, data)?;
        if member.is_directory {
            report.directories += 1;
        } else {
            report.files += 1;
            report.bytes += member.size;
        }
        Ok(())
    })?;
    if planned.next().is_some() {
        return Err(ArchiveError::Changed);
    }
    sync_all(root)?;
    Ok(report)
}

/// 从头读一遍归档，把检查过类型和大小的成员依次交给 `visit`。
fn read_members<R: Read + Seek>(
    source: &mut R,
    limits: Limits,
    mut visit: impl FnMut(Member, &mut dyn Read) -> Result<(), ArchiveError>,
) -> Result<(), ArchiveError> {
    source.rewind()?;
    let mut magic = [0_u8; 2];
    source.read_exact(&mut magic)?;
    source.rewind()?;
    let decoded: Box<dyn Read + '_> = if magic == [0x1f, 0x8b] {
        Box::new(GzDecoder::new(source))
    } else {
        Box::new(source)
    };

    let allowance = Rc::new(Cell::new(0));
    let mut archive = tar::Archive::new(Metered {
        inner: decoded,
        allowance: Rc::clone(&allowance),
    });
    let mut entries = archive.entries()?;
    let mut metadata = MAX_MEMBER_METADATA + limits.max_members as u64 * AVERAGE_METADATA;
    let mut total = 0;
    for index in 0.. {
        let granted = metadata.min(MAX_MEMBER_METADATA);
        allowance.set(granted);
        let next = entries.next().transpose();
        metadata -= granted - allowance.get();
        let mut entry = match next {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(_) if allowance.get() == 0 => return Err(ArchiveError::MetadataTooLarge),
            Err(error) => return Err(error.into()),
        };
        if index >= limits.max_members {
            return Err(ArchiveError::TooManyMembers {
                limit: limits.max_members,
            });
        }
        let member = inspect(&entry)?;
        total = member.size.saturating_add(total);
        for (size, limit) in [
            (member.size, limits.max_member_bytes),
            (total, limits.max_total_bytes),
        ] {
            if size > limit {
                return Err(ArchiveError::TooLarge {
                    name: member.name,
                    total: size,
                    limit,
                });
            }
        }

        allowance.set(u64::MAX);
        let size = member.size;
        let mut data = Counted {
            inner: (&mut entry).take(size),
            read: 0,
        };
        visit(member, &mut data)?;
        // `visit` 没读的部分在这里读掉，否则会算进下一个成员的元数据额度。
        io::copy(&mut data, &mut io::sink())?;
        if data.read != size {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
    }
    Ok(())
}

fn inspect<R: Read>(entry: &tar::Entry<'_, R>) -> Result<Member, ArchiveError> {
    let kind = entry.header().entry_type();
    let name = String::from_utf8_lossy(&entry.path_bytes()).to_string();
    if !(kind.is_dir() || kind.is_file()) {
        return Err(ArchiveError::ForbiddenMemberType {
            name,
            kind: kind_label(kind),
            target: entry.link_name().ok().flatten().map(Into::into),
        });
    }
    if name.starts_with('/') {
        return Err(ArchiveError::PathEscape {
            name,
            source: PathError::Escapes,
        });
    }
    Ok(Member {
        name,
        is_directory: kind.is_dir(),
        size: entry.size(),
        // 归档里的权限位只取“是不是程序”，不照搬全局可写或 setuid。
        executable: entry.header().mode().unwrap_or(0) & 0o111 != 0,
    })
}

fn kind_label(kind: tar::EntryType) -> &'static str {
    match kind {
        tar::EntryType::Symlink => "symlink",
        tar::EntryType::Link => "hardlink",
        tar::EntryType::Char => "character-device",
        tar::EntryType::Block => "block-device",
        tar::EntryType::Fifo => "fifo",
        _ => "unsupported-entry",
    }
}

fn destination(root: &Root, member: &Member) -> Result<Option<crate::Contained>, ArchiveError> {
    let name = &member.name;
    match root.resolve_for_create(name) {
        Ok(contained) => Ok(Some(contained)),
        // `tar -C dir .` 的第一个成员是 `./`，即目标目录自身。
        Err(PathError::Empty) if member.is_directory && !name.is_empty() => Ok(None),
        Err(PathError::SymlinkEscape { resolved, .. }) => Err(ArchiveError::SymlinkEscape {
            name: name.clone(),
            resolved,
        }),
        Err(source) => Err(ArchiveError::PathEscape {
            name: name.clone(),
            source,
        }),
    }
}

fn write_member(root: &Root, member: &Member, data: &mut dyn Read) -> Result<(), ArchiveError> {
    let Some(destination) = destination(root, member)? else {
        return Ok(());
    };
    if member.is_directory {
        return Ok(destination.create_dir_all()?);
    }
    let destination = destination.create_parent()?;
    let (directory, name) = destination.parent()?;
    let mode = if member.executable { 0o755 } else { 0o644 };
    replace(directory, name, Mode::from_raw_mode(mode), |file| {
        io::copy(data, file).map(|_| ())
    })?;
    Ok(())
}

/// 解包完成后一次性落盘，比逐个文件 `fsync` 快得多。
fn sync_all(root: &Root) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    rustix::fs::syncfs(File::open(root.as_path())?)?;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        rustix::fs::sync();
    }
    Ok(())
}

/// 限定解析器能读多少的读取器。额度用完即报错。
struct Metered<R> {
    inner: R,
    allowance: Rc<Cell<u64>>,
}

impl<R: Read> Read for Metered<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let allowance = self.allowance.get();
        if allowance == 0 && !buffer.is_empty() {
            return Err(io::Error::other("archive metadata limit reached"));
        }
        let length = buffer
            .len()
            .min(usize::try_from(allowance).unwrap_or(usize::MAX));
        let read = self.inner.read(&mut buffer[..length])?;
        self.allowance.set(allowance - read as u64);
        Ok(read)
    }
}

struct Counted<R> {
    inner: R,
    read: u64,
}

impl<R: Seek> Seek for Metered<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.read += read as u64;
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metered_reads_stop_at_the_allowance() {
        let allowance = Rc::new(Cell::new(5));
        let mut reader = Metered {
            inner: io::repeat(1),
            allowance: Rc::clone(&allowance),
        };
        let mut buffer = [0; 8];
        assert_eq!(reader.read(&mut buffer).unwrap(), 5);
        assert!(reader.read(&mut buffer).is_err());
        allowance.set(u64::MAX);
        assert_eq!(reader.read(&mut buffer).unwrap(), 8);
    }
}
