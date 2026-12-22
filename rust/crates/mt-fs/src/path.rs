use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{mkdirat, open, openat, Mode, OFlags};
use rustix::io::Errno;

/// `O_PATH` 只需要目录的执行权限，与按路径访问的要求相同。
#[cfg(target_os = "linux")]
const DIRECTORY: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
#[cfg(not(target_os = "linux"))]
const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// 路径被拒绝的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// 清理后为空。
    Empty,
    /// 含 `..`，或绝对路径不在根目录下。
    Escapes,
    /// 字面上在根内，经符号链接后落到根外。
    SymlinkEscape {
        requested: PathBuf,
        resolved: PathBuf,
        root: PathBuf,
    },
    NotFound,
    Io(io::ErrorKind),
}

impl std::fmt::Display for PathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(formatter, "path is empty"),
            Self::Escapes => write!(formatter, "path escapes the root"),
            Self::SymlinkEscape {
                requested,
                resolved,
                root,
            } => write!(
                formatter,
                "path {} resolves to {} which is outside the root {}",
                requested.display(),
                resolved.display(),
                root.display()
            ),
            Self::NotFound => write!(formatter, "path does not exist"),
            Self::Io(kind) => write!(formatter, "i/o error: {kind}"),
        }
    }
}

impl std::error::Error for PathError {}

impl From<io::Error> for PathError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            other => Self::Io(other),
        }
    }
}

impl From<Errno> for PathError {
    fn from(error: Errno) -> Self {
        io::Error::from(error).into()
    }
}

/// 路径必须留在其中的目录。根目录自身可以经由符号链接到达。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// 配置里的写法。数据库中的媒体路径以它开头。
    configured: PathBuf,
    canonical: PathBuf,
}

impl Root {
    pub fn new(path: impl AsRef<Path>) -> Result<Self, PathError> {
        let configured = path.as_ref().to_path_buf();
        let canonical = fs::canonicalize(&configured)?;
        if !canonical.is_dir() {
            return Err(PathError::Io(io::ErrorKind::NotADirectory));
        }
        Ok(Self {
            configured,
            canonical,
        })
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.canonical
    }

    /// 解析请求里的相对路径，目标必须存在。对应 Python 的 `_resolve_media_path`：
    /// 去掉 NUL，`\` 当作 `/`，开头的 `/` 忽略；符号链接可以指向根内任何位置。
    pub fn resolve_existing(&self, relative: &str) -> Result<Contained, PathError> {
        self.resolve_path(&self.canonical.join(clean_untrusted(relative)?))
    }

    /// 解析已保存的绝对路径，真实位置必须在根内。对应 Python 的 `_safe_local_file`。
    pub fn resolve_path(&self, path: &Path) -> Result<Contained, PathError> {
        let resolved = fs::canonicalize(path)?;
        self.confine(path, &resolved)?;
        let contained = self.bind(resolved)?;
        if contained.rest.components().count() > 1 {
            return Err(PathError::NotFound);
        }
        Ok(contained)
    }

    /// 解析将要写入的相对路径，末尾若干级可以还不存在。
    pub fn resolve_for_create(&self, relative: &str) -> Result<Contained, PathError> {
        let mut current = self.canonical.clone();
        for name in &clean_untrusted(relative)? {
            let next = current.join(name);
            current = match fs::symlink_metadata(&next) {
                Ok(metadata) if metadata.is_symlink() => {
                    let resolved = fs::canonicalize(&next)?;
                    self.confine(&next, &resolved)?;
                    resolved
                }
                Ok(_) => next,
                Err(error) if error.kind() == io::ErrorKind::NotFound => next,
                Err(error) => return Err(error.into()),
            };
        }
        self.bind(current)
    }

    /// 打开扫描登记的媒体文件。`path` 必须字面上在根内，但链接可以指向根外：
    /// Python 会扫描并播放指向其他磁盘的符号链接，不少媒体库就是这样组织的。
    pub fn open_library_file(&self, path: &Path) -> Result<File, PathError> {
        let relative = path
            .strip_prefix(&self.configured)
            .or_else(|_| path.strip_prefix(&self.canonical))
            .map_err(|_| PathError::Escapes)?;
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(PathError::Escapes);
        }
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = open(self.canonical.join(relative), flags, Mode::empty())?;
        Ok(regular_file(fd)?)
    }

    fn confine(&self, requested: &Path, resolved: &Path) -> Result<(), PathError> {
        if resolved.starts_with(&self.canonical) {
            return Ok(());
        }
        Err(PathError::SymlinkEscape {
            requested: requested.to_path_buf(),
            resolved: resolved.to_path_buf(),
            root: self.canonical.clone(),
        })
    }

    /// 从根目录逐级打开已解析的路径。它不含链接，途中遇到链接说明目录刚被替换，直接失败。
    fn bind(&self, path: PathBuf) -> Result<Contained, PathError> {
        let relative = path
            .strip_prefix(&self.canonical)
            .map_err(|_| PathError::Escapes)?;
        let mut directory = open(&self.canonical, DIRECTORY, Mode::empty())?;
        let mut rest = relative.components();
        while rest.clone().count() > 1 {
            let mut ahead = rest.clone();
            let Some(name) = ahead.next() else { break };
            match openat(&directory, name.as_os_str(), DIRECTORY, Mode::empty()) {
                Ok(next) => directory = next,
                Err(Errno::NOENT) => break,
                Err(error) => return Err(error.into()),
            }
            rest = ahead;
        }
        Ok(Contained {
            directory: Arc::new(directory),
            rest: rest.as_path().to_path_buf(),
            path,
        })
    }
}

/// 清理不可信的相对路径。含 `..` 的一律拒绝，不做折算。
pub fn clean_untrusted(relative: &str) -> Result<PathBuf, PathError> {
    let normalised = relative.replace('\0', "").replace('\\', "/");
    let mut cleaned = PathBuf::new();
    for component in Path::new(normalised.trim_start_matches('/')).components() {
        match component {
            Component::Normal(name) => cleaned.push(name),
            Component::CurDir => {}
            _ => return Err(PathError::Escapes),
        }
    }
    if cleaned.as_os_str().is_empty() {
        return Err(PathError::Empty);
    }
    Ok(cleaned)
}

/// 已确认在 [`Root`] 内的路径。
///
/// 持有解析时打开的目录，之后的读写都相对它进行：路径上的目录被换掉也不会影响目标。
#[derive(Debug, Clone)]
pub struct Contained {
    path: PathBuf,
    /// 路径上已存在的最深一级上级目录。
    directory: Arc<OwnedFd>,
    /// `directory` 之下的部分；上级目录都存在时只有文件名。
    rest: PathBuf,
}

impl Contained {
    /// 用于日志，或传给 ffmpeg 这类只接受路径的程序。自己读写时用 [`Self::open`] 等方法。
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// 以只读方式打开普通文件。
    pub fn open(&self) -> io::Result<File> {
        let (directory, name) = self.parent()?;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        regular_file(openat(directory, name, flags, Mode::empty())?)
    }

    /// 创建这个目录以及缺少的上级目录。
    pub fn create_dir_all(&self) -> io::Result<()> {
        self.descend(self.rest.components()).map(drop)
    }

    /// 创建缺少的上级目录。
    pub fn create_parent(&self) -> io::Result<Self> {
        let mut components = self.rest.components();
        let name = components.next_back();
        Ok(Self {
            directory: self.descend(components)?,
            rest: name.iter().collect(),
            path: self.path.clone(),
        })
    }

    fn descend<'a>(
        &self,
        components: impl Iterator<Item = Component<'a>>,
    ) -> io::Result<Arc<OwnedFd>> {
        let mut directory = Arc::clone(&self.directory);
        for name in components {
            match mkdirat(&directory, name.as_os_str(), Mode::from_raw_mode(0o777)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            directory = Arc::new(openat(
                &directory,
                name.as_os_str(),
                DIRECTORY,
                Mode::empty(),
            )?);
        }
        Ok(directory)
    }

    /// 上级目录的句柄与文件名。上级目录不存在时返回 `NotFound`。
    pub(crate) fn parent(&self) -> io::Result<(&OwnedFd, &OsStr)> {
        let mut components = self.rest.components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) => Ok((&self.directory, name)),
            (Some(_), Some(_)) => Err(io::ErrorKind::NotFound.into()),
            _ => Err(io::ErrorKind::IsADirectory.into()),
        }
    }
}

/// 媒体目录里可能有管道或设备文件，打开它们会卡住或没有意义。
fn regular_file(fd: impl Into<OwnedFd>) -> io::Result<File> {
    let file = File::from(fd.into());
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// 读取整个文件；超过 `limit` 字节则报错，不返回部分内容。
pub fn read_capped(contained: &Contained, limit: usize) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    contained
        .open()?
        .take(limit as u64 + 1)
        .read_to_end(&mut contents)?;
    if contents.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {limit} bytes", contained.path.display()),
        ));
    }
    Ok(contents)
}

/// 目录项落盘需要能 `fsync` 的句柄，`O_PATH` 的不行。
pub(crate) fn sync_directory(directory: impl AsFd) -> io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let readable = openat(directory, ".", flags, Mode::empty())?;
    match rustix::fs::fsync(readable) {
        // 部分网络与 FUSE 文件系统不支持同步目录。
        Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => Ok(()),
        other => Ok(other?),
    }
}
