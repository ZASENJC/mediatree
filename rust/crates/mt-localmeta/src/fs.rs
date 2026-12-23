//! Read-only access to media folders.

use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    /// Sockets, devices and the like.
    Other,
    /// A symbolic link whose target is missing.
    Broken,
}

/// One name in a directory; `kind` describes the target of a symbolic link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub is_symlink: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub kind: EntryKind,
    /// Device and inode, equal for two names of one file.
    pub id: (u64, u64),
    pub size: u64,
    pub modified: SystemTime,
    /// How many names the file has, as far as the file system says so.
    pub links: u64,
}

/// The file system as the scanner sees it. Paths are absolute and `/`-separated.
pub trait MediaFs: Send + Sync {
    /// Lists a directory in any order.
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>>;

    /// Follows symbolic links.
    fn stat(&self, path: &str) -> io::Result<Stat>;

    /// Reads a whole file; one larger than `limit` bytes is an error.
    fn read_file(&self, path: &str, limit: u64) -> io::Result<Vec<u8>>;

    /// Whether `path` itself is a symbolic link, with or without a target.
    fn is_link(&self, path: &str) -> bool;

    /// Identifies the file system `path` is on, where it says so. Unlike a device number
    /// this usually stays the same after a restart.
    fn file_system(&self, path: &str) -> Option<u64>;

    /// The mount points at `root` and below, as paths that start with `root`. `None` where
    /// the system has no such list.
    fn mounts(&self, root: &str) -> Option<Vec<String>>;
}

/// [`MediaFs`] on the real disk.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiskFs;

impl MediaFs for DiskFs {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = match entry.file_name().into_string() {
                Ok(name) => name,
                Err(name) => {
                    // The database stores paths as text, so such a name has no row.
                    tracing::warn!("跳过文件名不是 UTF-8 的条目: {dir}/{}", name.display());
                    continue;
                }
            };
            // Deleted while the directory was being read.
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let is_symlink = file_type.is_symlink();
            let kind = if is_symlink {
                std::fs::metadata(entry.path())
                    .map_or(EntryKind::Broken, |target| kind_of(target.file_type()))
            } else {
                kind_of(file_type)
            };
            entries.push(Entry {
                name,
                kind,
                is_symlink,
            });
        }
        Ok(entries)
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path)?;
        Ok(Stat {
            kind: kind_of(metadata.file_type()),
            id: (metadata.dev(), metadata.ino()),
            size: metadata.size(),
            modified: metadata.modified()?,
            links: metadata.nlink(),
        })
    }

    fn read_file(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("larger than {limit} bytes"),
            ));
        }
        Ok(bytes)
    }

    fn is_link(&self, path: &str) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())
    }

    fn file_system(&self, path: &str) -> Option<u64> {
        let id = rustix::fs::statvfs(path).ok()?.f_fsid;
        (id != 0).then_some(id)
    }

    fn mounts(&self, root: &str) -> Option<Vec<String>> {
        let table = std::fs::read("/proc/self/mountinfo").ok()?;
        let real = std::fs::canonicalize(root).ok()?;
        Some(mounts_below(
            &String::from_utf8_lossy(&table),
            real.to_str()?,
            root,
        ))
    }
}

/// `real` is `root` without symbolic links, as the kernel writes it.
pub(crate) fn mounts_below(table: &str, real: &str, root: &str) -> Vec<String> {
    let (real, root) = (real.trim_end_matches('/'), root.trim_end_matches('/'));
    let points = table.lines().filter_map(|line| line.split(' ').nth(4));
    points
        .filter_map(|point| {
            let point = unescape(point);
            let rest = point.strip_prefix(real)?;
            (rest.is_empty() || rest.starts_with('/')).then(|| format!("{root}{rest}"))
        })
        .collect()
}

/// Spaces, tabs, line ends and backslashes are written as three octal digits.
fn unescape(field: &str) -> String {
    let mut text = field.to_owned();
    for (code, plain) in [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ] {
        text = text.replace(code, plain);
    }
    text
}

fn kind_of(file_type: std::fs::FileType) -> EntryKind {
    if file_type.is_dir() {
        EntryKind::Dir
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

/// A directory's entries sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    entries: Vec<Entry>,
}

impl Listing {
    /// `None` when `dir` cannot be read.
    #[must_use]
    pub fn read(fs: &dyn MediaFs, dir: &str) -> Option<Self> {
        match fs.read_dir(dir) {
            Ok(entries) => Some(Self::new(entries)),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!("无法读取目录 {dir}: {error}");
                }
                None
            }
        }
    }

    #[must_use]
    pub fn new(mut entries: Vec<Entry>) -> Self {
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Self { entries }
    }

    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.entries
            .binary_search_by(|entry| entry.name.as_str().cmp(name))
            .ok()
            .map(|index| &self.entries[index])
    }

    /// Whether `name` is a regular file here, links to files included.
    #[must_use]
    pub fn has_file(&self, name: &str) -> bool {
        self.get(name)
            .is_some_and(|entry| entry.kind == EntryKind::File)
    }

    /// Whether `name` is a folder here, links to folders included.
    #[must_use]
    pub fn has_dir(&self, name: &str) -> bool {
        self.get(name)
            .is_some_and(|entry| entry.kind == EntryKind::Dir)
    }

    /// Names of regular files.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .map(|entry| entry.name.as_str())
    }
}

/// Directory listings read once and reused by every lookup of one scan or request.
///
/// Covers, NFOs, stills and sidecar audio of all files in a folder share its listing, and
/// covers of sibling folders share their parent's. Drop the cache when the pass ends.
pub struct DirCache<'fs> {
    fs: &'fs dyn MediaFs,
    listings: HashMap<String, Option<Arc<Listing>>>,
}

/// Enough for a folder's ancestors and subtitle folders; a full cache is simply refilled.
const MAX_LISTINGS: usize = 512;

impl<'fs> DirCache<'fs> {
    #[must_use]
    pub fn new(fs: &'fs dyn MediaFs) -> Self {
        Self {
            fs,
            listings: HashMap::new(),
        }
    }

    #[must_use]
    pub fn fs(&self) -> &'fs dyn MediaFs {
        self.fs
    }

    /// The listing of `dir`, or `None` when it cannot be read.
    pub fn list(&mut self, dir: &str) -> Option<Arc<Listing>> {
        if let Some(known) = self.listings.get(dir) {
            return known.clone();
        }
        let listing = Listing::read(self.fs, dir).map(Arc::new);
        if self.listings.len() >= MAX_LISTINGS {
            self.listings.clear();
        }
        self.listings.insert(dir.to_owned(), listing.clone());
        listing
    }
}

/// `dir/name`.
#[must_use]
pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The directory of a path, and its last component.
#[must_use]
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some(parts) => parts,
        None => (".", path),
    }
}
