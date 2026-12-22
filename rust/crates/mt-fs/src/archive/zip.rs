//! zip 解包，用于用户上传的插件包（DIFF-120）。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, Read, Seek};
use std::path::PathBuf;
use std::rc::Rc;

use ::zip::result::ZipError;
use ::zip::ZipArchive;

use super::{
    destination, sync_all, write_member, ArchiveError, Counted, ExtractReport, Limits, Member,
    Metered, AVERAGE_METADATA, MAX_MEMBER_METADATA,
};
use crate::path::{PathError, Root};

const KIND: u32 = 0o170_000;
const DIRECTORY: u32 = 0o040_000;
const REGULAR: u32 = 0o100_000;
const SYMLINK: u32 = 0o120_000;

/// 解包 zip，规则与 [`super::extract_archive`] 相同，成员名更严：不接受反斜杠、空段、`.`，
/// 也不接受只有大小写不同的名字。
///
/// 返回错误时 `root` 里可能留有部分文件，所以应解到临时目录，成功后再改名启用。
pub fn extract_zip<R: Read + Seek>(
    source: &mut R,
    root: &Root,
    limits: Limits,
) -> Result<ExtractReport, ArchiveError> {
    let allowance = Rc::new(Cell::new(
        MAX_MEMBER_METADATA + limits.max_members as u64 * AVERAGE_METADATA,
    ));
    let metered = Metered {
        inner: source,
        allowance: Rc::clone(&allowance),
    };
    // 中央目录会整个读进内存，成员数要读完才知道，所以先限定能读多少。
    let mut archive = ZipArchive::new(metered)?;
    allowance.set(u64::MAX);
    if archive.len() > limits.max_members {
        return Err(ArchiveError::TooManyMembers {
            limit: limits.max_members,
        });
    }
    if archive.has_duplicate_names() {
        return Err(ArchiveError::Duplicate);
    }
    // 中央目录与各成员自己的头部必须一致，否则别的工具看到的会是另一份内容。
    archive.validate_header_consistency()?;

    let mut plan = inspect(&mut archive, root)?;
    let mut total = 0;
    for (index, member) in plan.iter_mut().enumerate() {
        let left = limits.max_total_bytes - total;
        let limit = limits.max_member_bytes.min(left);
        member.size = read(&mut archive, index, limit, |data| {
            io::copy(data, &mut io::sink())?;
            Ok(())
        })?;
        if member.size > limit {
            let (total, limit) = if member.size > limits.max_member_bytes {
                (member.size, limits.max_member_bytes)
            } else {
                (total.saturating_add(member.size), limits.max_total_bytes)
            };
            let name = member.name.clone();
            return Err(ArchiveError::TooLarge { name, total, limit });
        }
        total += member.size;
    }

    let mut report = ExtractReport::default();
    for (index, member) in plan.iter().enumerate() {
        let written = read(&mut archive, index, member.size, |data| {
            write_member(root, member, data)
        })?;
        if written != member.size {
            return Err(ArchiveError::Changed);
        }
        if member.is_directory {
            report.directories += 1;
        } else {
            report.files += 1;
            report.bytes += written;
        }
    }
    sync_all(root)?;
    Ok(report)
}

/// 检查所有成员的名字和类型。`size` 要解出来才知道，先填 0。
fn inspect<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root: &Root,
) -> Result<Vec<Member>, ArchiveError> {
    let mut names = Names::default();
    let mut plan = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index)?;
        let name = String::from_utf8_lossy(entry.name_raw()).into_owned();
        if entry.encrypted() {
            return Err(ArchiveError::Encrypted { name });
        }
        names.add(&name)?;
        let is_directory = name.ends_with('/');
        let mode = entry.unix_mode().unwrap_or(0);
        let kind = match mode & KIND {
            0 => None,
            DIRECTORY if is_directory => None,
            REGULAR if !is_directory => None,
            SYMLINK => Some("symlink"),
            _ => Some("unsupported-entry"),
        };
        if let Some(kind) = kind {
            return Err(ArchiveError::ForbiddenMemberType {
                name,
                kind,
                target: None::<PathBuf>,
            });
        }
        let member = Member {
            name,
            is_directory,
            size: 0,
            executable: mode & 0o111 != 0,
        };
        destination(root, &member)?;
        plan.push(member);
    }
    Ok(plan)
}

/// 已经出现过的名字，不分大小写。值是它是不是文件。
#[derive(Default)]
struct Names(BTreeMap<String, bool>);

impl Names {
    fn add(&mut self, name: &str) -> Result<(), ArchiveError> {
        let is_file = !name.ends_with('/');
        let path = name.strip_suffix('/').unwrap_or(name);
        let is_plain = |part: &str| !matches!(part, "" | "." | "..");
        if path.contains(['\\', '\0', char::REPLACEMENT_CHARACTER])
            || !path.split('/').all(is_plain)
        {
            return Err(ArchiveError::PathEscape {
                name: name.to_owned(),
                source: PathError::Escapes,
            });
        }
        let folded = path.to_lowercase();
        for (end, _) in folded.match_indices('/') {
            if *self.0.entry(folded[..end].to_owned()).or_insert(false) {
                return Err(ArchiveError::Duplicate);
            }
        }
        match self.0.insert(folded, is_file) {
            // 目录可以先由它里面的文件带出来，再单独列出。
            Some(false) if !is_file => Ok(()),
            Some(_) => Err(ArchiveError::Duplicate),
            None => Ok(()),
        }
    }
}

/// 解出一个成员交给 `visit`，返回实际解出的字节数。超过 `limit` 就停下，返回值会大于 `limit`。
fn read<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    limit: u64,
    visit: impl FnOnce(&mut dyn Read) -> Result<(), ArchiveError>,
) -> Result<u64, ArchiveError> {
    let mut data = Counted {
        inner: archive.by_index(index)?.take(limit.saturating_add(1)),
        read: 0,
    };
    visit(&mut data)?;
    io::copy(&mut data, &mut io::sink())?;
    Ok(data.read)
}

impl From<ZipError> for ArchiveError {
    fn from(error: ZipError) -> Self {
        Self::InvalidZip(error.to_string())
    }
}
