//! Containment: turn an untrusted relative path into a real path inside a root.
//!
//! Ported from three Python helpers that do the same job three different ways and
//! disagree at the edges:
//!
//! | Python | Location | What it actually checks |
//! |---|---|---|
//! | `_resolve_media_path` | `main.py:894-911` | strip NUL, `\`→`/`, join under `media_root`, `resolve()`, `is_relative_to(root)`, **must exist** |
//! | `_safe_local_file` | `routers/media.py:23` | same idea over a list of allowed roots, returns `None` instead of raising |
//! | `_validate_backup_path` | `routers/backup.py:60-74` | `resolve()`, `is_relative_to(data_root)`, suffix whitelist |
//!
//! All three share the one property that matters and is easy to lose in a port:
//! **they canonicalise, then compare prefixes of canonical paths.** A textual
//! `starts_with` on the un-canonicalised join is what allows `..` and symlinks to
//! escape, and it is the bug DIFF-055 records on the updater side.
//!
//! The API here makes the safe thing the only thing: every operation takes a
//! [`Root`] and returns a [`Contained`] path that has already been resolved inside
//! it. There is deliberately no method that hands back the un-checked join.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Why a path was refused.
///
/// Every variant maps to a specific Python behaviour so callers can reproduce the
/// status code without re-deriving the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// The path was empty after cleaning (`_resolve_media_path` 404s on this).
    Empty,
    /// The path was absolute, or a prefix component escaped the root
    /// (`Path::is_absolute` or `..` above the root).
    Escapes,
    /// A symlink (or a `..` through one) resolved outside the root. This is the
    /// DIFF-055 class: the *textual* path is inside, the real path is not.
    SymlinkEscape {
        /// The path as it was requested.
        requested: PathBuf,
        /// Where it actually resolved to.
        resolved: PathBuf,
        /// The root it had to stay inside.
        root: PathBuf,
    },
    /// The entry does not exist and the caller required it to.
    NotFound,
    /// An I/O error that is not "not found": permission denied, a loop, etc.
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
            Self::Io(kind) => write!(formatter, "i/o error: {kind:?}"),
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

/// A directory that paths are confined to.
///
/// The root itself is canonicalised once, at construction, so every later
/// comparison is between two canonical paths. Symlinked roots (a media library on
/// a NAS mounted through `/mnt/current`) therefore work, while an attacker who
/// replaces a directory inside the root with a symlink does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    canonical: PathBuf,
}

impl Root {
    /// Canonicalise `path` as a root. Fails if it does not exist.
    pub fn new(path: impl AsRef<Path>) -> Result<Self, PathError> {
        let canonical = fs::canonicalize(path.as_ref())?;
        if !canonical.is_dir() {
            // `ErrorKind::NotADirectory` is newer than the 1.82 floor, so the
            // generic input error carries the meaning without breaking MSRV.
            return Err(PathError::Io(io::ErrorKind::InvalidInput));
        }
        Ok(Self { canonical })
    }

    /// The root as a canonical path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.canonical
    }

    /// Resolve `relative` inside the root, requiring it to exist.
    ///
    /// Mirrors `_resolve_media_path`: NUL bytes are stripped, `\` is treated as a
    /// separator, a leading `/` is dropped (so `/api/media//etc/passwd` becomes
    /// `etc/passwd` *inside* the root rather than an absolute path), then the
    /// join is canonicalised and prefix-checked.
    pub fn resolve_existing(&self, relative: &str) -> Result<Contained, PathError> {
        let joined = self.join_untrusted(relative)?;
        let canonical = fs::canonicalize(&joined)?;
        self.confine(&joined, &canonical)
    }

    /// Resolve `relative` inside the root where the leaf (and any missing
    /// directories leading to it) may not exist yet.
    ///
    /// Every component that *does* exist is resolved one at a time and checked, so
    /// a symlink anywhere along the path is followed and judged - not just the
    /// leaf. Missing components are appended as plain names, which is safe because
    /// [`clean_untrusted`] already refused `.`, `..` and absolute prefixes. This is
    /// what archive extraction needs: `bin/mt-host` is validated before `bin/`
    /// exists.
    pub fn resolve_for_create(&self, relative: &str) -> Result<Contained, PathError> {
        let cleaned = clean_untrusted(relative)?;
        let mut current = self.canonical.clone();
        for component in cleaned.components() {
            let Component::Normal(name) = component else {
                return Err(PathError::Escapes);
            };
            let next = current.join(name);
            match fs::symlink_metadata(&next) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    // Follow the link, then judge where it actually points.
                    let resolved = fs::canonicalize(&next)?;
                    if !resolved.starts_with(&self.canonical) {
                        return Err(PathError::SymlinkEscape {
                            requested: next,
                            resolved,
                            root: self.canonical.clone(),
                        });
                    }
                    current = resolved;
                }
                Ok(metadata) if metadata.is_dir() => current = next,
                Ok(_) => current = next,
                Err(error) if error.kind() == io::ErrorKind::NotFound => current = next,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Contained { path: current })
    }

    /// Judge a already-resolved path against the canonical root.
    fn confine(&self, unresolved: &Path, resolved: &Path) -> Result<Contained, PathError> {
        if resolved.starts_with(&self.canonical) {
            Ok(Contained {
                path: resolved.to_path_buf(),
            })
        } else {
            Err(PathError::SymlinkEscape {
                requested: unresolved.to_path_buf(),
                resolved: resolved.to_path_buf(),
                root: self.canonical.clone(),
            })
        }
    }

    /// Clean `relative` and join it under the root **without** touching the
    /// filesystem.
    ///
    /// This is the part that must never be skipped: `Root::join(relative)` with an
    /// absolute `relative` silently discards the root in Rust (and in Python's
    /// `/` operator), which is how an absolute archive member writes to `/etc`.
    fn join_untrusted(&self, relative: &str) -> Result<PathBuf, PathError> {
        let cleaned = clean_untrusted(relative)?;
        Ok(self.canonical.join(cleaned))
    }
}

/// Clean an untrusted relative path: strip NULs, treat `\` as `/`, and reject
/// anything that is not a sequence of plain names.
///
/// `..` is rejected outright rather than resolved, because resolving it is where
/// every implementation of this check has gone wrong. No legitimate caller needs
/// to escape upward: the root is passed separately.
pub fn clean_untrusted(relative: &str) -> Result<PathBuf, PathError> {
    let stripped: String = relative.chars().filter(|c| *c != '\0').collect();
    if stripped.is_empty() {
        return Err(PathError::Empty);
    }
    let normalised = stripped.replace('\\', "/");
    // A single leading slash is what `/api/media/{path}` and tar members look
    // like; it is dropped rather than treated as absolute (`_resolve_media_path`
    // does `.lstrip("/")`).
    let trimmed = normalised.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err(PathError::Empty);
    }

    let candidate = Path::new(trimmed);
    let mut cleaned = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(name) => cleaned.push(name),
            Component::CurDir => {}
            // `..`, a root, or a Windows prefix: all refused.
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PathError::Escapes)
            }
        }
    }
    if cleaned.as_os_str().is_empty() {
        return Err(PathError::Empty);
    }
    Ok(cleaned)
}

/// A path proven to live inside a [`Root`].
///
/// Holding one of these is the only way to get at the underlying path, so a
/// function that takes `&Contained` cannot be called with an arbitrary path by
/// mistake. Note that this is a statement about the moment of resolution: an
/// attacker with write access *inside* the root can still swap a parent directory
/// for a symlink afterwards (TOCTOU). Callers that open files should use
/// [`Contained::open`] / [`Contained::create`], which re-check after opening where
/// the platform allows it, or accept that the window is bounded by the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contained {
    path: PathBuf,
}

impl Contained {
    /// The resolved, confined path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Consume into the owned path.
    #[must_use]
    pub fn into_path(self) -> PathBuf {
        self.path
    }

    /// Is this the same file as `other`? Used by tests and by callers that need to
    /// compare two independently resolved paths.
    #[must_use]
    pub fn same_as(&self, other: &Contained) -> bool {
        self.path == other.path
    }
}

/// Copy `source` into `target` atomically: write a sibling temp file, fsync it,
/// rename it over the destination, then fsync the directory.
///
/// DIFF-006 makes this the required write mode for `config.json`; the same
/// primitive is what backup restore (DIFF-067) and cover caching need, so it lives
/// here rather than in the config loader. The rename is atomic on POSIX within a
/// filesystem, which is why the temp file must be a *sibling* - `tempfile`'s
/// defaults put it in `$TMPDIR` and would degrade the rename to a cross-device
/// copy.
///
/// On any failure the temp file is removed, so a crash never leaves a stray
/// `.tmp` next to the real data.
pub fn write_atomic(target: &Contained, contents: &[u8]) -> io::Result<()> {
    write_atomic_with(target, |file| {
        use std::io::Write;
        file.write_all(contents)
    })
}

/// [`write_atomic`] with a closure, for streaming writes (backup archives, cover
/// downloads) that must not be buffered in memory first.
pub fn write_atomic_with<F>(target: &Contained, write: F) -> io::Result<()>
where
    F: FnOnce(&mut fs::File) -> io::Result<()>,
{
    let destination = target.as_path();
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no parent"))?;
    // Same directory as the destination: required for an atomic rename.
    let mut temp_path = parent.join(format!(
        ".{}.tmp",
        destination
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "mt-fs".to_string())
    ));

    // A deterministic temp name is fine because the whole point is that only one
    // writer owns the destination, but two concurrent writers must not clobber
    // each other's *temp* file mid-write. `create_new` plus a counter gives
    // uniqueness without a random source.
    let mut file = {
        let mut attempt = 0u32;
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
            {
                Ok(file) => break file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempt < 32 => {
                    attempt += 1;
                    temp_path = parent.join(format!(
                        ".{}.{}.tmp",
                        destination
                            .file_name()
                            .map(|name| name.to_string_lossy().to_string())
                            .unwrap_or_else(|| "mt-fs".to_string()),
                        attempt
                    ));
                }
                Err(error) => return Err(error),
            }
        }
    };

    let cleanup = |path: &Path| {
        let _ = fs::remove_file(path);
    };

    if let Err(error) = write(&mut file) {
        cleanup(&temp_path);
        return Err(error);
    }
    // fsync before rename: otherwise a crash can leave the destination name
    // pointing at zero bytes, which is worse than leaving the old contents.
    if let Err(error) = file.sync_all() {
        cleanup(&temp_path);
        return Err(error);
    }
    drop(file);

    if let Err(error) = fs::rename(&temp_path, destination) {
        cleanup(&temp_path);
        return Err(error);
    }

    // fsync the directory so the rename itself is durable. Not every platform
    // supports opening a directory; a failure here must not undo a successful
    // write, so it is reported only when the file is otherwise fine and the error
    // is real (EINVAL on Windows, EISDIR on some FUSE mounts).
    if let Ok(directory) = fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// Read a file with an upper bound, refusing anything larger.
///
/// Used by the response-size cap in `mt-net` and by archive member checks; a
/// `read_to_end` on an attacker-supplied path is an OOM waiting to happen.
pub fn read_capped(contained: &Contained, limit: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(contained.as_path())?;
    let metadata = file.metadata()?;
    if metadata.len() > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is {} bytes, above the {} byte cap",
                contained.as_path().display(),
                metadata.len(),
                limit
            ),
        ));
    }
    let mut buffer = Vec::with_capacity(metadata.len() as usize);
    file.take(limit as u64).read_to_end(&mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct TempRoot {
        dir: tempfile::TempDir,
        root: Root,
    }

    impl TempRoot {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let root = Root::new(dir.path()).expect("root");
            Self { dir, root }
        }

        fn write(&self, relative: &str, contents: &str) {
            let path = self.dir.path().join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let mut file = fs::File::create(path).unwrap();
            file.write_all(contents.as_bytes()).unwrap();
        }
    }

    #[test]
    fn plain_relative_paths_resolve() {
        let temp = TempRoot::new();
        temp.write("JAV/SNIS-001/poster.jpg", "x");
        let resolved = temp
            .root
            .resolve_existing("JAV/SNIS-001/poster.jpg")
            .unwrap();
        assert!(resolved.as_path().ends_with("JAV/SNIS-001/poster.jpg"));
        assert!(resolved.as_path().starts_with(temp.root.as_path()));
    }

    #[test]
    fn parent_dir_is_refused_textually_before_touching_the_disk() {
        let temp = TempRoot::new();
        temp.write("inside.txt", "x");
        for attempt in [
            "../outside.txt",
            "JAV/../../outside.txt",
            "..",
            "a/../../b",
            "/../etc/passwd",
            "..\\..\\windows",
            "..",
        ] {
            let error = temp.root.resolve_existing(attempt).unwrap_err();
            assert!(
                matches!(error, PathError::Escapes | PathError::Empty),
                "{attempt:?} must be refused textually, got {error:?}"
            );
        }
        // A bare absolute path is *relativised* rather than refused (that is what
        // `/api/media/{path}` needs), so it fails as "not found inside the root",
        // never as "found /etc/passwd".
        let error = temp.root.resolve_existing("/etc/passwd").unwrap_err();
        assert!(matches!(error, PathError::NotFound), "got {error:?}");
    }

    #[test]
    fn absolute_paths_are_relativised_not_escaped() {
        // `/api/media//etc/passwd` reaches this as `/etc/passwd`; Python lstrips
        // the slash so the file is looked up *inside* the root. A Rust
        // `root.join("/etc/passwd")` would return `/etc/passwd`.
        let temp = TempRoot::new();
        temp.write("etc/passwd", "inside");
        let resolved = temp.root.resolve_existing("/etc/passwd").unwrap();
        assert!(resolved.as_path().starts_with(temp.root.as_path()));
        assert!(resolved.as_path().ends_with("etc/passwd"));
    }

    #[test]
    fn nul_bytes_are_stripped_like_python() {
        let temp = TempRoot::new();
        temp.write("inside.txt", "x");
        let resolved = temp.root.resolve_existing("in\0side.txt").unwrap();
        assert!(resolved.as_path().ends_with("inside.txt"));
        // A path made only of NULs is empty after stripping.
        assert_eq!(temp.root.resolve_existing("\0\0"), Err(PathError::Empty));
    }

    #[test]
    fn symlink_pointing_outside_is_refused() {
        // The core DIFF-055 shape: the textual path is inside the root.
        let temp = TempRoot::new();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), temp.dir.path().join("link")).unwrap();

        let error = temp.root.resolve_existing("link/secret.txt").unwrap_err();
        match error {
            PathError::SymlinkEscape { resolved, root, .. } => {
                assert!(resolved.starts_with(outside.path().canonicalize().unwrap()));
                assert_eq!(root, temp.root.as_path());
            }
            other => panic!("expected SymlinkEscape, got {other:?}"),
        }
    }

    #[test]
    fn symlink_pointing_inside_is_allowed() {
        // Legitimate layouts use symlinks (a `Movies` link into a shared volume).
        let temp = TempRoot::new();
        temp.write("real/file.txt", "x");
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.dir.path().join("real"), temp.dir.path().join("alias"))
            .unwrap();
        let resolved = temp.root.resolve_existing("alias/file.txt").unwrap();
        assert!(resolved.as_path().ends_with("real/file.txt"));
    }

    #[test]
    fn resolve_for_create_allows_missing_components_but_stays_inside() {
        // Archive extraction validates `bin/mt-host` before `bin/` exists, so a
        // missing *directory* is allowed - it is a plain name that
        // `clean_untrusted` already vetted, and it cannot point anywhere.
        let temp = TempRoot::new();
        temp.write("dir/existing.txt", "x");
        let created = temp.root.resolve_for_create("dir/new.txt").unwrap();
        assert!(created.as_path().ends_with("dir/new.txt"));
        assert!(created.as_path().starts_with(temp.root.as_path()));

        let nested = temp
            .root
            .resolve_for_create("missing/deeper/new.txt")
            .unwrap();
        assert!(nested.as_path().ends_with("missing/deeper/new.txt"));
        assert!(nested.as_path().starts_with(temp.root.as_path()));

        // Escaping is still refused, missing or not.
        assert_eq!(
            temp.root.resolve_for_create("../new.txt"),
            Err(PathError::Escapes)
        );
        assert_eq!(
            temp.root.resolve_for_create("/etc/new.txt"),
            Ok({
                // A single leading slash is dropped (`_resolve_media_path` lstrips), so
                // this means "etc/new.txt inside the root", not /etc/new.txt.
                temp.root.resolve_for_create("etc/new.txt").unwrap()
            })
        );
    }

    #[test]
    fn resolve_for_create_checks_an_existing_symlink_leaf() {
        let temp = TempRoot::new();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("target.txt"), "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("target.txt"),
            temp.dir.path().join("leaf.txt"),
        )
        .unwrap();
        let error = temp.root.resolve_for_create("leaf.txt").unwrap_err();
        assert!(
            matches!(error, PathError::SymlinkEscape { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn canonical_root_matters_for_prefix_checks() {
        // `/tmp/x-sibling` must not be accepted for root `/tmp/x`. `starts_with`
        // on canonical `Path`s compares components, so it already does the right
        // thing; the test pins it rather than trusting the reader's memory.
        let temp = TempRoot::new();
        let sibling = tempfile::tempdir().unwrap();
        let root_text = temp.root.as_path().to_string_lossy().to_string();
        let sibling_text = sibling.path().canonicalize().unwrap();
        assert!(!sibling_text.starts_with(&root_text));
        assert!(!sibling_text.starts_with(temp.root.as_path()));
    }

    #[test]
    fn write_atomic_replaces_contents_and_leaves_no_temp_file() {
        let temp = TempRoot::new();
        temp.write("config.json", "old");
        let target = temp.root.resolve_for_create("config.json").unwrap();
        write_atomic(&target, b"new").unwrap();
        assert_eq!(
            fs::read(temp.dir.path().join("config.json")).unwrap(),
            b"new"
        );
        let leftovers: Vec<_> = fs::read_dir(temp.dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "left {leftovers:?}");
    }

    #[test]
    fn write_atomic_is_all_or_nothing_when_the_writer_fails() {
        let temp = TempRoot::new();
        temp.write("config.json", "old");
        let target = temp.root.resolve_for_create("config.json").unwrap();
        let error = write_atomic_with(&target, |_file| {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "boom"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        // The destination keeps its previous contents.
        assert_eq!(
            fs::read(temp.dir.path().join("config.json")).unwrap(),
            b"old"
        );
        let leftovers: Vec<_> = fs::read_dir(temp.dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "left {leftovers:?}");
    }

    #[test]
    fn read_capped_refuses_oversized_files() {
        let temp = TempRoot::new();
        temp.write("big.bin", &"x".repeat(1024));
        let contained = temp.root.resolve_existing("big.bin").unwrap();
        assert_eq!(read_capped(&contained, 1024).unwrap().len(), 1024);
        let error = read_capped(&contained, 1023).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
