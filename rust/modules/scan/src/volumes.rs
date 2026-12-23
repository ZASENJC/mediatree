//! Which disk a file is on.

use std::collections::{BTreeSet, HashMap, HashSet};

use mt_localmeta::{split_path, MediaFs};

/// The mounts in a library right now.
pub(crate) struct Mounts<'a> {
    fs: &'a dyn MediaFs,
    /// Without it only mounts of another device are noticed.
    listed: Option<HashSet<String>>,
}

impl<'a> Mounts<'a> {
    pub(crate) fn read(fs: &'a dyn MediaFs, root: &str) -> Self {
        let listed = fs.mounts(root).map(|paths| paths.into_iter().collect());
        Self { fs, listed }
    }

    pub(crate) fn contains(&self, folder: &str) -> bool {
        if let Some(listed) = &self.listed {
            return listed.contains(folder);
        }
        let device = |path| self.fs.stat(path).ok().map(|stat| stat.id.0);
        let own = device(folder);
        own.is_some() && own != device(split_path(folder).0)
    }

    /// Those that `paths` are on.
    pub(crate) fn of<'p>(
        &self,
        root: &str,
        paths: impl Iterator<Item = &'p String>,
    ) -> BTreeSet<String> {
        let mut looked_at = HashSet::new();
        let mut mounts = BTreeSet::new();
        for path in paths {
            let mut folder = split_path(path).0;
            while folder.len() >= root.len() && looked_at.insert(folder) {
                if self.contains(folder) {
                    mounts.insert(folder.to_owned());
                }
                folder = split_path(folder).0;
            }
        }
        mounts
    }
}

/// The disks that files are on.
#[derive(Clone)]
pub(crate) struct Volumes {
    pub mounts: BTreeSet<String>,
    /// See [`MediaFs::file_system`]. By mount, and that of the media root.
    file_systems: HashMap<String, Option<u64>>,
}

impl Volumes {
    pub(crate) fn of<'p>(
        fs: &dyn MediaFs,
        root: &str,
        files: impl Iterator<Item = &'p String>,
    ) -> Self {
        let mounts = Mounts::read(fs, root).of(root, files);
        let folders = mounts.iter().map(String::as_str).chain([root]);
        let file_systems = folders.map(|folder| (folder.to_owned(), fs.file_system(folder)));
        Self {
            file_systems: file_systems.collect(),
            mounts,
        }
    }

    /// Adds what was there `before`, which wins.
    pub(crate) fn add(&mut self, before: &Self) {
        self.mounts.extend(before.mounts.iter().cloned());
        let before = before.file_systems.iter();
        self.file_systems
            .extend(before.map(|(folder, id)| (folder.clone(), *id)));
    }

    pub(crate) fn file_system(&self, root: &str, path: &str) -> Option<u64> {
        let volume = volume_of(root, path, |folder| self.mounts.contains(folder));
        *self.file_systems.get(volume)?
    }
}

/// The closest folder above `path` that `is_mount`, or `root`.
pub(crate) fn volume_of<'a>(
    root: &'a str,
    path: &'a str,
    is_mount: impl Fn(&str) -> bool,
) -> &'a str {
    let mut path = path;
    loop {
        let folder = split_path(path).0;
        // The root may be empty, and nothing is above `/`.
        if folder.len() <= root.len() || folder.len() == path.len() {
            return root;
        }
        if is_mount(folder) {
            return folder;
        }
        path = folder;
    }
}

/// Whether `path` is somewhere below `folder`.
pub(crate) fn is_inside(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder.trim_end_matches('/'))
        .is_some_and(|rest| rest.starts_with('/'))
}
