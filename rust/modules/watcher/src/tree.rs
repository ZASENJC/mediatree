//! What a library's folders contain, and how that differs from an earlier look.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::SystemTime;

use mt_localmeta::should_skip_dir;

/// Files a scan reads. A video is only found, not read, so its content does not matter.
const SIDECAR_EXTS: [&str; 9] = [
    "nfo", "srt", "ass", "ssa", "vtt", "jpg", "jpeg", "png", "webp",
];

/// The entries of every folder, by path below the root; the root itself is the empty path.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Tree {
    folders: HashMap<String, Vec<Item>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    name: String,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Folder,
    /// Size and modification time, `None` if the file vanished meanwhile.
    Sidecar(Option<(u64, SystemTime)>),
    Other,
}

impl Tree {
    /// Reads all folders the way a scan walks them; `enter` sees each one before it is read.
    ///
    /// Fails only when the root cannot be read. Another unreadable folder keeps what
    /// `previous` knows about it, because an error does not mean that its files are gone.
    pub(crate) fn read(
        root: &Path,
        previous: Option<&Tree>,
        enter: &mut dyn FnMut(&Path),
    ) -> io::Result<Tree> {
        let mut tree = Tree::default();
        enter(root);
        let items = read_folder(root)?;
        let mut pending = subfolders("", &items);
        tree.folders.insert(String::new(), items);
        while let Some(folder) = pending.pop() {
            let path = root.join(&folder);
            enter(&path);
            match read_folder(&path) {
                Ok(items) => {
                    pending.extend(subfolders(&folder, &items));
                    tree.folders.insert(folder, items);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => {
                    if let Some(previous) = previous {
                        tree.keep(previous, folder);
                    }
                }
            }
        }
        Ok(tree)
    }

    fn keep(&mut self, previous: &Tree, folder: String) {
        let mut pending = vec![folder];
        while let Some(folder) = pending.pop() {
            if let Some(items) = previous.folders.get(&folder) {
                pending.extend(subfolders(&folder, items));
                self.folders.insert(folder, items.clone());
            }
        }
    }

    pub(crate) fn folders(&self) -> usize {
        self.folders.len()
    }

    /// Whether the root holds nothing at all, as an unmounted mount point does.
    pub(crate) fn is_empty(&self) -> bool {
        self.folders.get("").is_none_or(Vec::is_empty)
    }

    /// Adds the paths that were added, removed or modified since `earlier`.
    pub(crate) fn changes_since(&self, earlier: &Tree, changes: &mut BTreeSet<String>) {
        for (folder, items) in &self.folders {
            match earlier.folders.get(folder) {
                Some(before) => compare(folder, before, items, changes),
                // Either new, and then its parent reports it, too, or unreadable until now.
                None => drop(changes.insert(folder.clone())),
            }
        }
    }
}

fn read_folder(path: &Path) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        // The scan leaves out names that are not UTF-8, too.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let kind = match entry.file_type() {
            Ok(kind) if kind.is_dir() && should_skip_dir(&name) => continue,
            Ok(kind) if kind.is_dir() => Kind::Folder,
            _ if is_sidecar(&name) => {
                let metadata = fs::metadata(entry.path());
                let stamp = |found: fs::Metadata| Some((found.len(), found.modified().ok()?));
                Kind::Sidecar(metadata.ok().and_then(stamp))
            }
            _ => Kind::Other,
        };
        items.push(Item { name, kind });
    }
    items.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(items)
}

fn is_sidecar(name: &str) -> bool {
    let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
    extension.is_some_and(|found| {
        SIDECAR_EXTS
            .iter()
            .any(|ext| ext.eq_ignore_ascii_case(found))
    })
}

fn subfolders(folder: &str, items: &[Item]) -> Vec<String> {
    let folders = items.iter().filter(|item| item.kind == Kind::Folder);
    folders.map(|item| join(folder, &item.name)).collect()
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// Merges two sorted listings of one folder.
fn compare(folder: &str, before: &[Item], after: &[Item], changes: &mut BTreeSet<String>) {
    let (mut before, mut after) = (before.iter().peekable(), after.iter().peekable());
    loop {
        let order = match (before.peek(), after.peek()) {
            (Some(old), Some(new)) => old.name.cmp(&new.name),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return,
        };
        let old = if order.is_le() { before.next() } else { None };
        let new = if order.is_ge() { after.next() } else { None };
        if old != new {
            if let Some(item) = old.or(new) {
                changes.insert(join(folder, &item.name));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;

    struct Folder {
        dir: tempfile::TempDir,
        tree: Tree,
    }

    impl Folder {
        fn new(files: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut folder = Self {
                dir,
                tree: Tree::default(),
            };
            files.iter().for_each(|name| folder.write(name, ""));
            folder.changes();
            folder
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        /// What changed since the last call.
        fn changes(&mut self) -> Vec<String> {
            let tree = Tree::read(self.dir.path(), Some(&self.tree), &mut |_| {}).unwrap();
            let mut changes = BTreeSet::new();
            tree.changes_since(&self.tree, &mut changes);
            self.tree = tree;
            changes.into_iter().collect()
        }
    }

    #[test]
    fn additions_removals_and_renames() {
        let mut folder = Folder::new(&["a/1.mkv", "a/2.mkv", "b/c/3.mkv"]);
        assert!(folder.changes().is_empty());
        folder.write("a/3.mkv", "");
        fs::remove_file(folder.path("a/1.mkv")).unwrap();
        assert_eq!(folder.changes(), ["a/1.mkv", "a/3.mkv"]);
        fs::rename(folder.path("b"), folder.path("d")).unwrap();
        assert_eq!(folder.changes(), ["b", "d", "d/c"]);
        // Other files count, too, as they did in Python; a download may end in a rename.
        folder.write("a/4.mkv.part", "");
        assert_eq!(folder.changes(), ["a/4.mkv.part"]);
    }

    #[test]
    fn only_the_content_of_sidecar_files_matters() {
        let mut folder = Folder::new(&["a/1.mkv", "a/movie.NFO", "a/poster.jpg"]);
        folder.write("a/1.mkv", "longer");
        assert!(folder.changes().is_empty());
        folder.write("a/movie.NFO", "<movie/>");
        assert_eq!(folder.changes(), ["a/movie.NFO"]);
    }

    #[test]
    fn folders_a_scan_skips_are_not_watched() {
        let mut folder = Folder::new(&["a/1.mkv"]);
        for name in [".trash/1.mkv", "a/.hidden", "__MACOSX/1.mkv"] {
            folder.write(name, "");
        }
        std::os::unix::fs::symlink("..", folder.path("a/up")).unwrap();
        assert_eq!(folder.changes(), ["a/up"]);
        folder.write("2.mkv", "");
        assert_eq!(folder.changes(), ["2.mkv"]);
    }

    #[test]
    fn an_unreadable_folder_has_not_lost_its_files() {
        let mut folder = Folder::new(&["a/b/1.mkv", "c/2.mkv"]);
        let access = |mode| fs::Permissions::from_mode(mode);
        fs::set_permissions(folder.path("a"), access(0o000)).unwrap();
        if fs::read_dir(folder.path("a")).is_ok() {
            return; // root reads everything
        }
        assert!(folder.changes().is_empty());
        fs::set_permissions(folder.path("a"), access(0o700)).unwrap();
        folder.write("a/b/2.mkv", "");
        assert_eq!(folder.changes(), ["a/b/2.mkv"]);
        let missing = Tree::read(&folder.path("missing"), None, &mut |_| {});
        assert!(missing.is_err());
    }
}
