//! Step 1 of `04 §2`: unpack an application package into `data/modules/<id>/<sha>/`.
//!
//! `02 §5` gives the staging area its own row: "`data/modules/<id>/<sha>/` — 新增：热替换
//! 暂存区". This module is the only writer of it, and it writes the way `04 §2` step 1
//! requires: **extract first, publish second**.
//!
//! # The DIFF-055 shape of the problem
//!
//! `updater.py:1007-1016` (`_safe_extract_tar`) checked every member's *name* and then
//! called `extractall`, which follows the symlinks it had already written. B9 reproduced
//! an archive that writes outside the target directory even though no single member name
//! escapes (DIFF-055, approved). The fix lives in `mt_fs::archive::extract_file`: it
//! validates the whole archive — **including `linkname`** — before writing a byte, and
//! refuses symlinks, hardlinks and devices outright.
//!
//! So this module does not parse tar itself. It calls `mt_fs` and inherits the
//! guarantee, which is also red line 5's rule ("涉及文件路径的操作必须通过 `mt-fs`").
//!
//! # Why a scratch directory, and why it is under `modules_root`
//!
//! Extraction goes to `data/modules/.incoming/<sha>/` and each module is then **renamed**
//! into `data/modules/<id>/<sha>/`. Two reasons:
//!
//! * a `rename` inside one filesystem is atomic, so a half-extracted package can never be
//!   mistaken for a staged one. A `cp` of the same tree would leave a window where
//!   `module.json` exists but `bin/` does not, and step 2 would fail with a confusing
//!   "entry does not exist".
//! * `.incoming` sorts before every module id and starts with a dot, so it is not a
//!   module directory to anything that enumerates `modules_root`.
//!
//! A failed step 2 deletes the finished stage (`04 §2` row 1: "删除暂存目录"), and
//! [`discard`] is that operation. It never deletes a directory outside
//! `data/modules/<id>/`.

use std::path::Path;

use mt_fs::archive::{self, Limits};
use mt_fs::Root;

use super::staging::Stage;

/// The scratch directory application packages are unpacked into.
pub const INCOMING: &str = ".incoming";

/// Limits for an application package.
///
/// Tighter than `mt_fs::archive::Limits::default()` on purpose: an application package is
/// a few hundred megabytes of binaries, and the default's 100 000 members / 2 GiB is sized
/// for a *backup* (which may hold the media index). A package above these numbers is not
/// something this build produced.
#[must_use]
pub fn package_limits() -> Limits {
    Limits {
        max_members: 20_000,
        max_total_bytes: 512 * 1024 * 1024,
        max_member_bytes: 256 * 1024 * 1024,
    }
}

/// Why staging failed.
#[derive(Debug)]
pub enum StageError {
    /// The package could not be extracted (DIFF-055's refusals land here).
    Archive(String),
    /// The package has no `modules/<id>/module.json` for any module, i.e. it is not an
    /// application package this build understands.
    NotAPackage(String),
    /// A filesystem step failed.
    Io {
        /// What was being done.
        detail: String,
    },
    /// The stage path was unusable.
    Stage(super::staging::ValidationFailure),
}

impl std::fmt::Display for StageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StageError::Archive(detail) => write!(formatter, "无法解压应用包：{detail}"),
            StageError::NotAPackage(detail) => write!(formatter, "应用包结构不正确：{detail}"),
            StageError::Io { detail } => write!(formatter, "暂存时出错：{detail}"),
            StageError::Stage(failure) => formatter.write_str(&failure.message()),
        }
    }
}

impl std::error::Error for StageError {}

/// Unpacks `package` and publishes every module it contains as a [`Stage`].
///
/// `package_sha256` names the staging directories (`02 §5`'s `<sha>`), so the caller
/// computes it over the archive bytes — that is what makes a retried download land on the
/// same directory instead of a second copy.
///
/// Returns the stages in id order. A module whose stage already exists is **not**
/// re-extracted: the same package hash means the same bytes, so the stage is already what
/// step 2 would produce.
///
/// # Errors
///
/// [`StageError`] when the archive is refused (DIFF-055, DIFF-066), when it holds no
/// `modules/<id>/module.json`, or when a filesystem step fails. The scratch directory is
/// removed on every path except success.
pub fn stage_package(
    package: &Path,
    package_sha256: &str,
    modules_root: &Path,
) -> Result<Vec<Stage>, StageError> {
    // The scratch directory is emptied first: a leftover from a killed run would make the
    // rename below move a stale tree.
    let incoming = modules_root.join(INCOMING).join(package_sha256);
    if incoming.exists() {
        std::fs::remove_dir_all(&incoming).map_err(|error| StageError::Io {
            detail: format!("cannot clear {}: {error}", incoming.display()),
        })?;
    }
    std::fs::create_dir_all(&incoming).map_err(|error| StageError::Io {
        detail: format!("cannot create {}: {error}", incoming.display()),
    })?;

    // Red line 5 + DIFF-055: `mt-fs` validates every member *and its linkname* before it
    // writes anything.
    let result = (|| {
        let root = Root::new(&incoming).map_err(|error| StageError::Io {
            detail: format!("{}: {error}", incoming.display()),
        })?;
        archive::extract_file(package, &root, package_limits())
            .map_err(|error| StageError::Archive(error.to_string()))
    })();

    let outcome = match result {
        Ok(_) => publish(&incoming, modules_root, package_sha256),
        Err(error) => Err(error),
    };
    // The scratch directory never survives a call: on success its contents have been
    // renamed away, on failure it holds exactly the tree that was refused.
    let _ = std::fs::remove_dir_all(&incoming);
    outcome
}

/// Moves `incoming/modules/<id>/` to `modules_root/<id>/<sha>/` for every module.
fn publish(
    incoming: &Path,
    modules_root: &Path,
    package_sha256: &str,
) -> Result<Vec<Stage>, StageError> {
    let modules_dir = incoming.join("modules");
    let entries = std::fs::read_dir(&modules_dir).map_err(|error| {
        StageError::NotAPackage(format!(
            "{} 不存在或不可读（应用包必须含 modules/<id>/module.json）：{error}",
            modules_dir.display()
        ))
    })?;

    let mut ids: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| StageError::Io {
            detail: format!("{}: {error}", modules_dir.display()),
        })?;
        if !entry.path().is_dir() {
            continue;
        }
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !entry.path().join("module.json").is_file() {
            // A directory without a manifest is not a module. Skipping it rather than
            // failing is what lets a package ship a shared `modules/lib/` helper.
            continue;
        }
        ids.push(id);
    }
    ids.sort();

    if ids.is_empty() {
        return Err(StageError::NotAPackage(format!(
            "{} 下没有含 module.json 的模块目录",
            modules_dir.display()
        )));
    }

    let mut stages = Vec::with_capacity(ids.len());
    for id in ids {
        let stage = Stage::new(modules_root, &id, package_sha256).map_err(StageError::Stage)?;
        if stage.directory.exists() {
            // Already staged from this exact package: nothing to do.
            stages.push(stage);
            continue;
        }
        if let Some(parent) = stage.directory.parent() {
            std::fs::create_dir_all(parent).map_err(|error| StageError::Io {
                detail: format!("cannot create {}: {error}", parent.display()),
            })?;
        }
        std::fs::rename(modules_dir.join(&id), &stage.directory).map_err(|error| {
            StageError::Io {
                detail: format!(
                    "cannot publish {} to {}: {error}",
                    id,
                    stage.directory.display()
                ),
            }
        })?;
        stages.push(stage);
    }
    Ok(stages)
}

/// `04 §2` row 1: "第 2 步：校验失败 → 拒绝激活；更新状态显示失败原因（中文）；删除暂存目录".
///
/// Refuses to delete anything that is not `<modules_root>/<id>/<sha>`, so a bug in a
/// caller cannot turn a refusal into `rm -rf data/modules`.
///
/// # Errors
///
/// [`StageError::Io`] when the directory exists but cannot be removed. A caller reports
/// that as a warning: the stage is inert (nothing points at it) and the next attempt
/// overwrites it.
pub fn discard(stage: &Stage) -> Result<(), StageError> {
    if !stage.directory.exists() {
        return Ok(());
    }
    // Defence in depth: the stage was built by `Stage::new`, so its last two components
    // are a validated id and a validated hash. Checking them again here is what keeps a
    // future `Stage { .. }` literal from being able to delete a shared directory.
    let parent = stage.directory.parent();
    let grandparent = parent.and_then(Path::parent);
    let shape_ok = stage
        .directory
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == stage.package_sha256)
        && parent
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == stage.module)
        && grandparent.is_some();
    if !shape_ok {
        return Err(StageError::Io {
            detail: format!("拒绝删除形状不正确的暂存目录 {}", stage.directory.display()),
        });
    }
    std::fs::remove_dir_all(&stage.directory).map_err(|error| StageError::Io {
        detail: format!("cannot remove {}: {error}", stage.directory.display()),
    })
}

/// Deletes every stage of `module` except `keep` — which is what step 8 actually needs.
///
/// `04 §2` step 8: "旧代次的文件保留到"有一个更新的版本成功激活"为止（保证总能回退一版）".
/// So the caller passes the *previous* version's hash as `keep` after activating a newer
/// one, and everything older goes. Two hashes are ever needed: the running one and the one
/// a rollback would return to.
///
/// # Errors
///
/// [`StageError::Io`] when a directory cannot be read or removed.
pub fn prune(
    modules_root: &Path,
    module: &str,
    keep: &[String],
) -> Result<Vec<String>, StageError> {
    let directory = modules_root.join(module);
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(&directory).map_err(|error| StageError::Io {
        detail: format!("{}: {error}", directory.display()),
    })?;
    let mut removed = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| StageError::Io {
            detail: format!("{}: {error}", directory.display()),
        })?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if keep.iter().any(|hash| hash == &name) {
            continue;
        }
        if !entry.path().is_dir() {
            continue;
        }
        std::fs::remove_dir_all(entry.path()).map_err(|error| StageError::Io {
            detail: format!("cannot remove {}: {error}", entry.path().display()),
        })?;
        removed.push(name);
    }
    removed.sort();
    Ok(removed)
}

/// The SHA-256 of a file, lower-case hex, streamed so a 300 MB package does not have to
/// fit twice in memory.
///
/// # Errors
///
/// [`StageError::Io`] when the file cannot be read.
pub fn file_sha256(path: &Path) -> Result<String, StageError> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|error| StageError::Io {
        detail: format!("{}: {error}", path.display()),
    })?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| StageError::Io {
            detail: format!("{}: {error}", path.display()),
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(mt_auth::bytes_to_hex(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    #[test]
    fn discarding_a_stage_removes_only_that_stage() {
        let root = temp_root();
        let modules_root = root.path().join("modules");
        std::fs::create_dir_all(&modules_root).expect("modules root");
        let hash = "a".repeat(64);
        let stage = Stage::new(&modules_root, "catalog", &hash).expect("stage");
        std::fs::create_dir_all(stage.directory.join("bin")).expect("stage dir");
        std::fs::write(stage.directory.join("module.json"), b"{}").expect("manifest");
        let sibling = Stage::new(&modules_root, "catalog", &"b".repeat(64)).expect("sibling");
        std::fs::create_dir_all(&sibling.directory).expect("sibling dir");

        discard(&stage).expect("discarded");
        assert!(!stage.directory.exists());
        assert!(sibling.directory.exists(), "another stage is untouched");
        // Discarding an already-absent stage is a no-op, not an error.
        discard(&stage).expect("idempotent");
    }

    /// A `Stage` hand-built with the wrong shape is refused, so a caller bug can never turn
    /// a refusal into `rm -rf data/modules`.
    #[test]
    fn discard_refuses_a_stage_outside_the_layout() {
        let root = temp_root();
        let modules_root = root.path().join("modules");
        let shared = modules_root.join("catalog");
        std::fs::create_dir_all(&shared).expect("shared");
        let mut stage = Stage::new(&modules_root, "catalog", &"a".repeat(64)).expect("stage");
        stage.directory = shared.clone();
        let error = discard(&stage).expect_err("refused");
        assert!(shared.exists(), "the shared directory must survive");
        assert!(error.to_string().contains("拒绝删除"), "{error}");
    }

    #[test]
    fn pruning_keeps_the_hashes_it_is_told_to() {
        let root = temp_root();
        let modules_root = root.path().join("modules");
        let keep = "a".repeat(64);
        let previous = "b".repeat(64);
        let older = "c".repeat(64);
        for hash in [&keep, &previous, &older] {
            let stage = Stage::new(&modules_root, "catalog", hash).expect("stage");
            std::fs::create_dir_all(&stage.directory).expect("dir");
        }
        let removed =
            prune(&modules_root, "catalog", &[keep.clone(), previous.clone()]).expect("prune");
        assert_eq!(removed, vec![older.clone()]);
        assert!(Stage::new(&modules_root, "catalog", &keep)
            .expect("stage")
            .directory
            .exists());
        assert!(Stage::new(&modules_root, "catalog", &previous)
            .expect("stage")
            .directory
            .exists());
        // An absent module directory prunes nothing.
        assert!(prune(&modules_root, "absent", &[])
            .expect("prune")
            .is_empty());
    }

    #[test]
    fn the_file_hash_is_the_sha256_of_the_bytes() {
        let root = temp_root();
        let path = root.path().join("payload");
        std::fs::write(&path, b"abc").expect("write");
        // The canonical SHA-256 of "abc".
        assert_eq!(
            file_sha256(&path).expect("hash"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(file_sha256(&root.path().join("absent")).is_err());
    }

    #[test]
    fn the_package_limits_are_tighter_than_a_backup_archive() {
        let limits = package_limits();
        let default = Limits::default();
        assert!(limits.max_members < default.max_members);
        assert!(limits.max_total_bytes < default.max_total_bytes);
    }

    /// An empty directory is not an application package; the error names what was missing.
    #[test]
    fn a_directory_without_modules_cannot_be_published() {
        let root = temp_root();
        let incoming = root.path().join("incoming");
        std::fs::create_dir_all(incoming.join("bin")).expect("bin");
        let error = publish(&incoming, root.path(), &"a".repeat(64)).expect_err("no modules");
        assert!(matches!(error, StageError::NotAPackage(_)), "{error:?}");
        assert!(error.to_string().contains("应用包结构不正确"), "{error}");
    }

    /// A `modules/<id>/` directory without a `module.json` is skipped rather than refused,
    /// so a package may ship a shared helper directory.
    #[test]
    fn a_directory_without_a_manifest_is_skipped() {
        let root = temp_root();
        let incoming = root.path().join("incoming");
        std::fs::create_dir_all(incoming.join("modules/shared/lib")).expect("shared");
        std::fs::create_dir_all(incoming.join("modules/catalog")).expect("catalog");
        std::fs::write(incoming.join("modules/catalog/module.json"), b"{}").expect("manifest");
        let modules_root = root.path().join("modules");
        std::fs::create_dir_all(&modules_root).expect("modules root");
        let stages = publish(&incoming, &modules_root, &"a".repeat(64)).expect("published");
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].module, "catalog");
        assert!(modules_root.join("catalog").join("a".repeat(64)).is_dir());
        assert!(!modules_root.join("shared").exists());
    }
}
