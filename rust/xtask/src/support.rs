//! Shared plumbing for the xtask subcommands: locating the repository, walking
//! source trees, reading `cargo metadata`, and collecting findings.
//!
//! Everything here is deliberately dependency-free apart from `serde_json`
//! (needed for `cargo metadata`). A check that needs to parse Rust source keeps
//! its own tokenizer; a check that needs YAML uses [`crate::yaml`].

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// A single problem found by a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Repository-relative path, or a bare label when there is no file.
    pub location: String,
    /// 1-based line number, when known.
    pub line: Option<usize>,
    pub message: String,
}

impl Finding {
    pub fn at(path: &Path, line: usize, message: impl Into<String>) -> Self {
        Self {
            location: display_path(path),
            line: Some(line),
            message: message.into(),
        }
    }

    pub fn in_file(path: &Path, message: impl Into<String>) -> Self {
        Self {
            location: display_path(path),
            line: None,
            message: message.into(),
        }
    }

    pub fn global(message: impl Into<String>) -> Self {
        Self {
            location: "<workspace>".to_string(),
            line: None,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{}: {}", self.location, line, self.message),
            None => write!(f, "{}: {}", self.location, self.message),
        }
    }
}

/// Result of one check: findings plus the counts the report prints.
#[derive(Debug, Default)]
pub struct Report {
    /// Human-readable name, e.g. `check-deps`.
    pub name: &'static str,
    /// One line per thing that was inspected, for the "N checked" summary.
    pub scanned: usize,
    /// Lines of context worth keeping even when the check passes.
    pub notes: Vec<String>,
    /// Defects this check did not cause and may not fix, printed on every run so
    /// they cannot be forgotten, but non-blocking: failing CI over a file the card
    /// does not own would block every other lane on someone else's fix.
    pub warnings: Vec<Finding>,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }

    pub fn note(&mut self, note: impl Into<String>) {
        self.notes.push(note.into());
    }

    pub fn push(&mut self, finding: Finding) {
        self.findings.push(finding);
    }

    /// Record a non-blocking defect, already reported to the owning lane.
    pub fn warn(&mut self, finding: Finding) {
        self.warnings.push(finding);
    }

    pub fn extend(&mut self, findings: impl IntoIterator<Item = Finding>) {
        self.findings.extend(findings);
    }

    pub fn is_ok(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Locate the repository root that contains this workspace.
///
/// `CARGO_MANIFEST_DIR` points at `rust/xtask`, so the repository root is two
/// levels up. We resolve it through the filesystem (not string arithmetic) and
/// verify the marker files, so a broken worktree fails with a clear message
/// instead of silently checking the wrong directory.
pub fn repo_root() -> io::Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.join("..").join("..");
    let root = root.canonicalize()?;
    if !root.join("contracts").join("routes.yaml").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{} does not look like the MediaTree repository: contracts/routes.yaml is missing",
                root.display()
            ),
        ));
    }
    Ok(root)
}

/// The `rust/` directory (the cargo workspace root).
pub fn rust_dir(root: &Path) -> PathBuf {
    root.join("rust")
}

/// Format a path relative to the repository root for reports. Paths outside the
/// root are shown absolute, which only happens for genuine configuration errors.
pub fn display_path(path: &Path) -> String {
    let Ok(root) = repo_root() else {
        return path.display().to_string();
    };
    let absolute = if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&root.join(path))
    };
    match absolute.strip_prefix(&root) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => absolute.display().to_string(),
    }
}

/// Remove `.` and `..` components without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    result.push("..");
                }
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Every file under `dir` whose name ends with one of `extensions`, skipping
/// `target/`, `node_modules/` and `.git/`. Deterministic order (sorted), so two
/// runs print identical output.
pub fn walk_files(dir: &Path, extensions: &[&str]) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    walk_into(dir, extensions, &mut files)?;
    files.sort();
    Ok(files)
}

fn walk_into(dir: &Path, extensions: &[&str], files: &mut Vec<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A missing optional directory is not an error: the workspace grows
        // card by card, so `rust/modules` may not exist yet.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if file_type.is_dir() {
            if should_skip_dir(&name) {
                continue;
            }
            walk_into(&path, extensions, files)?;
        } else if file_type.is_file() && extensions.iter().any(|ext| name.ends_with(ext)) {
            files.push(path);
        }
    }
    Ok(())
}

fn should_skip_dir(name: &str) -> bool {
    matches!(name, "target" | "node_modules" | ".git" | "dist")
}

/// Read a file as UTF-8, turning a decode failure into a finding-friendly error.
pub fn read_text(path: &Path) -> io::Result<String> {
    fs::read_to_string(path)
}

/// The parsed `cargo metadata --no-deps` output.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub packages: Vec<Package>,
    /// Absolute path of the workspace root (the directory holding `rust/Cargo.toml`).
    pub root: PathBuf,
    /// `[workspace.metadata]` as JSON. `cargo xtask check-owners` reads the lane
    /// table from here instead of re-parsing TOML by hand: cargo has already
    /// resolved multi-line arrays, comments and quoting for us.
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct Package {
    /// Cargo package name, e.g. `mod-catalog`.
    pub name: String,
    /// Absolute manifest path.
    pub manifest_path: PathBuf,
    /// Repository-relative form of `manifest_path`.
    pub relative_manifest: String,
    /// Absolute directory of the crate.
    pub dir: PathBuf,
    pub targets: Vec<Target>,
    pub dependencies: Vec<Dependency>,
}

#[derive(Debug, Clone)]
pub struct Target {
    pub kind: Vec<String>,
    pub name: String,
    pub src_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Dependency {
    pub name: String,
    pub path: Option<PathBuf>,
}

impl Workspace {
    /// Load the workspace from `rust/` by shelling out to `cargo metadata`.
    ///
    /// Using cargo's own view (rather than re-parsing every Cargo.toml) means
    /// `check-deps` sees path dependencies and renamed dependencies exactly as
    /// the compiler will.
    pub fn load(root: &Path) -> Result<Self, String> {
        let dir = rust_dir(root);
        let output = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string()))
            .current_dir(&dir)
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .output()
            .map_err(|error| format!("cannot run `cargo metadata`: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "`cargo metadata` failed with {}:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let json: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("cannot parse `cargo metadata` output: {error}"))?;
        let workspace_root = PathBuf::from(
            json.get("workspace_root")
                .and_then(|v| v.as_str())
                .unwrap_or_default(),
        );
        let root_normalized = normalize(root);
        let mut packages = Vec::new();
        for item in json
            .get("packages")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let manifest_path = item
                .get("manifest_path")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let manifest_path = PathBuf::from(manifest_path);
            let relative_manifest = manifest_path
                .strip_prefix(&root_normalized)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| manifest_path.display().to_string());
            let dir = manifest_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let targets = item
                .get("targets")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .map(|target| Target {
                    kind: target
                        .get("kind")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|k| k.as_str().map(str::to_string))
                        .collect(),
                    name: target
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    src_path: PathBuf::from(
                        target
                            .get("src_path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default(),
                    ),
                })
                .collect();
            let dependencies = item
                .get("dependencies")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .map(|dependency| Dependency {
                    name: dependency
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    path: dependency
                        .get("path")
                        .and_then(|v| v.as_str())
                        .map(PathBuf::from),
                })
                .collect();
            packages.push(Package {
                name: item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                manifest_path,
                relative_manifest,
                dir,
                targets,
                dependencies,
            });
        }
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        let metadata = json
            .get("metadata")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        Ok(Self {
            packages,
            root: workspace_root,
            metadata,
        })
    }

    /// The `[workspace.metadata.mediatree.lanes]` table: lane id -> owned path
    /// prefixes. Empty when the table is absent, which `check-owners` reports.
    pub fn lanes(&self) -> Vec<(String, Vec<String>)> {
        let lanes = self
            .metadata
            .get("mediatree")
            .and_then(|value| value.get("lanes"));
        let Some(lanes) = lanes.and_then(|value| value.as_object()) else {
            return Vec::new();
        };
        lanes
            .iter()
            .map(|(lane, paths)| {
                let paths = paths
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                (lane.clone(), paths)
            })
            .collect()
    }

    /// The workspace root manifest (`rust/Cargo.toml`), which is not a package.
    pub fn root_manifest(&self) -> PathBuf {
        self.root.join("Cargo.toml")
    }

    /// Workspace members whose manifest lives under `prefix` (repo-relative,
    /// forward slashes), e.g. `rust/modules/`.
    pub fn under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a Package> + 'a {
        self.packages
            .iter()
            .filter(move |package| package.relative_manifest.starts_with(prefix))
    }
}

/// A source file with its lines, used by the textual checks.
pub struct SourceFile {
    pub path: PathBuf,
    pub text: String,
}

impl SourceFile {
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let text = read_text(&path)?;
        Ok(Self { path, text })
    }

    /// Iterate `(1-based line number, line)`.
    pub fn lines(&self) -> impl Iterator<Item = (usize, &str)> {
        self.text
            .lines()
            .enumerate()
            .map(|(index, line)| (index + 1, line))
    }
}

/// Join findings into the "problem" block every check prints on failure.
pub fn render_findings(findings: &[Finding], limit: usize) -> String {
    let mut out = String::new();
    for (index, finding) in findings.iter().enumerate() {
        if index == limit {
            let _ = writeln!(out, "  ... and {} more", findings.len() - limit);
            break;
        }
        let _ = writeln!(out, "  - {finding}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_resolves_parent_components() {
        assert_eq!(
            normalize(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(normalize(Path::new("../x")), PathBuf::from("../x"));
    }

    #[test]
    fn repo_root_contains_the_contract() {
        let root = repo_root().expect("repo root");
        assert!(root.join("contracts/routes.yaml").is_file());
        assert!(root.join("rust/Cargo.toml").is_file());
    }

    #[test]
    fn findings_render_with_and_without_line_numbers() {
        let with_line = Finding::at(Path::new("/repo/rust/x.rs"), 7, "boom");
        let without = Finding::global("nope");
        assert!(with_line.to_string().ends_with(":7: boom"));
        assert!(without.to_string().contains("nope"));
    }
}

/// True when this Cargo.toml declares its own `[workspace]` table.
///
/// Such a crate is a separate workspace root rather than a member of
/// `rust/Cargo.toml`. Listing it in `members` would make cargo fail with
/// "multiple workspace roots found", so `check-owners` must treat it as
/// legitimately absent instead of reporting it as unowned.
pub fn is_workspace_root(manifest: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return false;
    };
    text.lines()
        .map(str::trim)
        .any(|line| line == "[workspace]" || line == "[workspace.package]")
}
