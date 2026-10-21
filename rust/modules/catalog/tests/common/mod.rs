//! Test-only helpers: read-only copies of the shared fixture databases.
//!
//! # Why a copy, and why a temporary one
//!
//! The B6 golden database and the A6 corpus database live under `fixtures/`, which
//! the B lane owns. Opening them **in place** looks attractive (no duplication) but
//! pollutes that directory: a WAL-mode database gets a `-shm` and a `-wal` sidecar
//! the first time anything opens it, so a test run leaves untracked files in a tree
//! this card does not own.
//!
//! Copying once per test process solves both problems: the copy is always exactly the
//! current golden (no stale duplicate in the repository), and the sidecars land in a
//! `tempfile::TempDir` that is deleted when the test ends.
//!
//! # What is *not* copied
//!
//! `tests/fixtures/diff_019.db` and `diff_021.db` are checked in, because they are
//! deliberate deltas a reviewer must be able to diff. They are copied too, for the
//! same sidecar reason.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// A temp directory holding the fixture databases, alive as long as this value.
#[derive(Debug)]
pub struct Fixtures {
    dir: TempDir,
    repo: PathBuf,
}

impl Fixtures {
    /// Copies every fixture database into a fresh temp directory.
    ///
    /// # Panics
    ///
    /// If a source database is missing — a fixture that disappeared must fail loudly
    /// rather than let a test assert against an empty result.
    #[must_use]
    pub fn new() -> Self {
        let repo = repo_root();
        let dir = TempDir::new().expect("a temp directory");
        for source in [
            repo.join("fixtures/golden/catalog_queries/catalog_queries.db"),
            repo.join("fixtures/db/user-state.db"),
        ] {
            let name = source
                .file_name()
                .expect("a file name")
                .to_string_lossy()
                .into_owned();
            // Two sources share no file name today; assert it so a future addition
            // cannot silently overwrite one with the other.
            let target = dir.path().join(&name);
            assert!(
                !target.exists(),
                "two fixture databases are both named {name}"
            );
            std::fs::copy(&source, &target).unwrap_or_else(|error| {
                panic!("cannot copy {}: {error}", source.display());
            });
        }
        for name in ["diff_019.db", "diff_021.db"] {
            let source = repo.join("rust/modules/catalog/tests/fixtures").join(name);
            std::fs::copy(&source, dir.path().join(name)).unwrap_or_else(|error| {
                panic!(
                    "cannot copy {}: {error} (run tests/fixtures/build_diff_fixtures.py)",
                    source.display()
                );
            });
        }
        Self { dir, repo }
    }

    /// The golden `catalog_queries.db` (B6).
    #[must_use]
    pub fn golden(&self) -> PathBuf {
        self.dir.path().join("catalog_queries.db")
    }

    /// The A6 corpus database.
    #[must_use]
    pub fn corpus(&self) -> PathBuf {
        self.dir.path().join("user-state.db")
    }

    /// A checked-in delta database.
    #[must_use]
    pub fn delta(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The repository root, for the fixtures that stay where they are.
    #[must_use]
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// D2's `cases.json`: the dataset → function-arguments map the B6 golden was
    /// generated from.
    ///
    /// Read **in place** from `rust/crates/mt-store/tests/fixtures/catalog/`, because
    /// it is that crate's own artifact (its builder script writes it). Copying it
    /// here would let the copy go stale and quietly stop covering a new dataset.
    #[must_use]
    pub fn cases_json(&self) -> PathBuf {
        self.repo
            .join("rust/crates/mt-store/tests/fixtures/catalog/cases.json")
    }
}

impl Default for Fixtures {
    fn default() -> Self {
        Self::new()
    }
}

/// `rust/modules/catalog` → the repository root.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .to_path_buf()
}
