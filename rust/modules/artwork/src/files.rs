use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use mt_fs::{write_atomic_with, Root};

use crate::keys;

/// 数据目录里存放图片的三个目录，与 Python 相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shelf {
    /// 封面，以及用户上传的图片。
    Covers,
    /// 剧集截图和下载的剧照。
    Stills,
    /// 续播截图。
    Continue,
}

impl Shelf {
    pub const ALL: [Self; 3] = [Self::Covers, Self::Stills, Self::Continue];

    #[must_use]
    pub fn directory(self) -> &'static str {
        match self {
            Self::Covers => "covers",
            Self::Stills => "stills",
            Self::Continue => "stills/continue",
        }
    }
}

/// 图片文件的存取。全是阻塞操作。
#[derive(Debug, Clone)]
pub struct Files {
    data_dir: PathBuf,
}

/// 一个缓存文件。
#[derive(Debug)]
pub struct Entry {
    pub key: String,
    pub path: PathBuf,
    pub age: Duration,
    pub size: u64,
}

impl Files {
    #[must_use]
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    #[must_use]
    pub fn directory(&self, shelf: Shelf) -> PathBuf {
        self.data_dir.join(shelf.directory())
    }

    /// 存进 `episode_still_local` 的写法，数据目录保持配置里的样子。
    #[must_use]
    pub fn path(&self, shelf: Shelf, key: &str) -> PathBuf {
        self.directory(shelf).join(format!("{key}.jpg"))
    }

    /// 打开缓存的图片。`key` 可以来自请求，只接受单个文件名。
    #[must_use]
    pub fn open(&self, shelf: Shelf, key: &str) -> Option<File> {
        if key.is_empty() || key.contains(['/', '\\', '\0']) {
            return None;
        }
        let root = Root::new(self.directory(shelf)).ok()?;
        let file = root.resolve_existing(&format!("{key}.jpg")).ok()?;
        let file = file.open().ok()?;
        // 空文件是写到一半留下的。
        let metadata = file.metadata().ok()?;
        (metadata.is_file() && metadata.len() > 0).then_some(file)
    }

    /// 图片是否已经存在。准备引用它时调用：刷新修改时间，清理任务就不会删掉它。
    #[must_use]
    pub fn claim(&self, shelf: Shelf, key: &str) -> bool {
        const FRESH: Duration = Duration::from_secs(24 * 3600);
        let Some(file) = self.open(shelf, key) else {
            return false;
        };
        let modified = file.metadata().and_then(|metadata| metadata.modified());
        if modified.is_ok_and(|modified| age(modified) > FRESH) {
            // 所有者可以在只读句柄上改时间；改不了也不影响使用。
            let _ = file.set_modified(SystemTime::now());
        }
        true
    }

    pub fn save(&self, shelf: Shelf, key: &str, jpeg: &[u8]) -> io::Result<()> {
        let directory = self.directory(shelf);
        fs::create_dir_all(&directory)?;
        let root = Root::new(&directory).map_err(io::Error::other)?;
        let target = root
            .resolve_for_create(&format!("{key}.jpg"))
            .map_err(io::Error::other)?;
        write_atomic_with(&target, 0o644, |file| file.write_all(jpeg))
    }

    pub fn remove(&self, shelf: Shelf, key: &str) -> io::Result<()> {
        match fs::remove_file(self.path(shelf, key)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// 已保存的图片所在的本地文件，真实位置必须在 `roots` 之一内（`_safe_local_file`）。
    #[must_use]
    pub fn open_local(&self, path: &str, media_root: &Path) -> Option<File> {
        let roots = [
            self.directory(Shelf::Covers),
            self.directory(Shelf::Stills),
            media_root.to_path_buf(),
        ];
        roots.iter().find_map(|root| {
            let file = Root::new(root).ok()?.resolve_path(Path::new(path)).ok()?;
            file.open().ok()
        })
    }

    /// 名字符合缓存键的文件。其他文件不归本模块管。
    #[must_use]
    pub fn entries(&self, shelf: Shelf) -> Vec<Entry> {
        let mut found = Vec::new();
        self.visit(shelf, |name, path, metadata| {
            let Some(key) = name.strip_suffix(".jpg").filter(|key| keys::is_digest(key)) else {
                return;
            };
            found.push(Entry {
                key: key.to_owned(),
                path,
                age: metadata.modified().map_or(Duration::ZERO, age),
                size: metadata.len(),
            });
        });
        found
    }

    /// 删除中断的写入留下的临时文件。正在写的文件只存在几秒，不会被误删。
    pub fn sweep(&self) {
        for shelf in Shelf::ALL {
            self.visit(shelf, |name, path, metadata| {
                let limit = if name.starts_with(".mt-") && name.ends_with(".tmp") {
                    60
                } else if name.ends_with(".tmp.jpg") {
                    // Python 的续播截图临时文件。
                    3600
                } else {
                    return;
                };
                if metadata.modified().map_or(Duration::ZERO, age) > Duration::from_secs(limit) {
                    let _ = fs::remove_file(path);
                }
            });
        }
    }

    fn visit(&self, shelf: Shelf, mut visit: impl FnMut(&str, PathBuf, fs::Metadata)) {
        let directory = self.directory(shelf);
        // 只用来找可以删除的文件。目录换成了链接时，里面的文件不一定是缓存。
        let real = self
            .data_dir
            .canonicalize()
            .map(|data| data.join(shelf.directory()));
        if !matches!((real, directory.canonicalize()), (Ok(real), Ok(found)) if real == found) {
            return;
        }
        let entries = fs::read_dir(directory).into_iter().flatten();
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if let (true, Some(name)) = (metadata.is_file(), entry.file_name().to_str()) {
                visit(name, entry.path(), metadata);
            }
        }
    }
}

fn age(modified: SystemTime) -> Duration {
    modified.elapsed().unwrap_or_default()
}
