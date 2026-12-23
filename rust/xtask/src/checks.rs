//! The red-line checks behind `cargo xtask check-*`.
//!
//! Each function returns a [`Report`]; `main` decides the exit code. Checks are
//! written to be useful on an empty workspace: they report what they inspected
//! and pass with zero findings, so C1 can land before any module exists, and the
//! same code starts failing the moment a card breaks a red line.
//!
//! Ownership: these checks encode `docs/rust-refactor/06-collaboration.md`
//! section 3. When a red line changes, the corresponding function changes in the
//! same commit (C lane owns `rust/xtask/`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::routes::{self, DeclaredRow, RouteContract};
use crate::support::{self, Finding, Package, Report, SourceFile, Workspace};

/// Crate path prefixes, relative to `rust/`.
const STORAGE_ALLOWED: &[&str] = &["services/storaged/", "crates/mt-store/", "services/host/"];
/// Everything a module may depend on: pure shared libraries plus the contract
/// crates (red line 2).
const MODULE_DEPENDENCY_ALLOWLIST: &[&str] = &[
    "crates/contracts/",
    "crates/storage-api/",
    "crates/sdk/",
    "crates/mt-ipc/",
    "crates/mt-proc/",
    "crates/mt-net/",
    "crates/mt-fs/",
    "crates/mt-auth/",
    "crates/mt-naming/",
    "crates/mt-localmeta/",
    "crates/mt-store/",
];

/// Path whose *source* is not subject to the source-level red lines.
///
/// `rust/xtask/` is the checker itself: it necessarily contains the literal
/// needles it searches for (`rusqlite::`, `static mut`, `Lazy<Mutex<`) and the
/// fixture strings its self-tests assert on. Scanning it would make every red
/// line report its own detector. Red lines 3 and 4 govern modules, plugins,
/// services and the shared libraries, so leaving out the tool is the intended
/// scope rather than an exemption for real code - `check-owners`, which has no
/// needle strings, still scans the whole workspace.
const CHECKER_PATH: &str = "xtask/";

/// Directories under `rust/` that hold one crate per child. They carry no lane
/// of their own; every child does (07-workstreams.md section 1).
const CONTAINER_DIRS: &[&str] = &["crates", "services", "modules", "plugins", "tools"];

// --------------------------------------------------------------------------- //
// check-deps
// --------------------------------------------------------------------------- //

/// Red line 2: `rust/modules/*` and `rust/plugins/*` may only depend on the
/// contract crates and the `mt-*` shared libraries - never on another module,
/// another plugin, a service, or a tool.
pub fn check_deps(root: &Path) -> Report {
    let mut report = Report::new("check-deps");
    let workspace = match Workspace::load(root) {
        Ok(workspace) => workspace,
        Err(error) => {
            report.push(Finding::global(error));
            return report;
        }
    };

    let module_like: Vec<&Package> = workspace
        .under("rust/modules/")
        .chain(workspace.under("rust/plugins/"))
        .collect();
    if module_like.is_empty() {
        report.note("no module or plugin crate exists yet (W0: only xtask)");
    }

    for package in &module_like {
        report.scanned += 1;
        for dependency in &package.dependencies {
            let Some(path) = &dependency.path else {
                // External crates are not covered by red line 2; ADR-004 governs
                // which of them are allowed at all (cargo-deny).
                continue;
            };
            let Ok(canonical) = path.canonicalize() else {
                report.push(Finding::in_file(
                    &package.manifest_path,
                    format!(
                        "path dependency `{}` points at {} which does not exist",
                        dependency.name,
                        path.display()
                    ),
                ));
                continue;
            };
            let relative = relative_to_rust(root, &canonical);
            if !MODULE_DEPENDENCY_ALLOWLIST
                .iter()
                .any(|allowed| relative.starts_with(allowed))
            {
                report.push(Finding::in_file(
                    &package.manifest_path,
                    format!(
                        "{} depends on `{}` ({}). Modules and plugins may only depend on crates/contracts, \
                         crates/storage-api, crates/sdk and the mt-* shared libraries (06 red line 2). \
                         Use the internal API, an event, or a read-only query instead.",
                        package.name, dependency.name, relative
                    ),
                ));
            }
        }
    }

    // A crate outside the four owned roots is a structural smell: it would sit in
    // the workspace without a lane owning it.
    for package in &workspace.packages {
        let relative = &package.relative_manifest;
        let inside_known_root = [
            "rust/crates/",
            "rust/services/",
            "rust/modules/",
            "rust/plugins/",
            "rust/tools/",
            "rust/xtask/",
        ]
        .iter()
        .any(|prefix| relative.starts_with(prefix));
        if !inside_known_root {
            report.push(Finding::in_file(
                &package.manifest_path,
                format!(
                    "{} lives outside the lanes of 07-workstreams.md section 1",
                    package.name
                ),
            ));
        }
    }

    report.note(format!(
        "{} workspace member(s) inspected",
        workspace.packages.len()
    ));
    report
}

/// Format an absolute crate directory as `crates/foo/` (relative to `rust/`).
fn relative_to_rust(root: &Path, path: &Path) -> String {
    let rust = support::rust_dir(root);
    let relative = path.strip_prefix(&rust).unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.ends_with('/') {
        text
    } else {
        format!("{text}/")
    }
}

// --------------------------------------------------------------------------- //
// check-sql
// --------------------------------------------------------------------------- //

/// Red line 3: `rusqlite` and SQL string literals may only appear in
/// `services/storaged`, `crates/mt-store` and `services/host` (runtime.db only).
pub fn check_sql(root: &Path) -> Report {
    let mut report = Report::new("check-sql");
    let workspace = match Workspace::load(root) {
        Ok(workspace) => workspace,
        Err(error) => {
            report.push(Finding::global(error));
            return report;
        }
    };

    let mut rusqlite_users = 0;
    for package in &workspace.packages {
        let relative = relative_to_rust(root, &package.dir);
        let allowed = STORAGE_ALLOWED
            .iter()
            .any(|prefix| relative.starts_with(prefix));
        let declares = declares_dependency(&package.manifest_path, "rusqlite");
        if declares {
            rusqlite_users += 1;
            if !allowed {
                report.push(Finding::in_file(
                    &package.manifest_path,
                    format!(
                        "{} declares `rusqlite`, but only {STORAGE_ALLOWED:?} may touch SQLite (06 red line 3). \
                         Call a typed query from mt-store instead.",
                        package.name
                    ),
                ));
            }
        }
    }

    for file in crate_sources(&workspace) {
        let relative = relative_to_rust(root, &file.path);
        if STORAGE_ALLOWED
            .iter()
            .any(|prefix| relative.starts_with(prefix))
            || relative.starts_with(CHECKER_PATH)
        {
            continue;
        }
        let Ok(source) = SourceFile::load(file.path.clone()) else {
            continue;
        };
        report.scanned += 1;
        report.extend(scan_sql_lines(&source));
    }

    if rusqlite_users == 0 {
        report.note("no crate declares rusqlite yet (W0)");
    }
    report.note(format!(
        "{} crate source file(s) scanned outside the storage layer; {} crate(s) declare rusqlite",
        report.scanned, rusqlite_users
    ));
    report
}

/// Does one source file (which is *not* in the storage layer) contain an SQLite
/// entry point or an SQL statement?
///
/// Extracted from [`check_sql`] so it can be unit-tested against literal
/// snippets: on an empty W0 workspace nothing outside `xtask/` exists, and a
/// check that reports "0 scanned" forever is indistinguishable from a check that
/// silently does nothing.
fn scan_sql_lines(source: &SourceFile) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (lineno, line) in source.lines() {
        // A commented-out example or a doc mention is not a violation.
        if line.trim_start().starts_with("//") {
            continue;
        }
        for (needle, label) in SQL_NEEDLES {
            if !line.contains(needle) {
                continue;
            }
            findings.push(Finding::at(
                &source.path,
                lineno,
                format!(
                    "`{needle}` is an SQLite call ({label}) outside the storage layer. \
                     Allowed only in {STORAGE_ALLOWED:?} (06 red line 3)."
                ),
            ));
        }
    }
    findings
}

/// SQLite entry points we forbid outside the storage layer. Deliberately
/// specific (`Connection::open`, not `open`) to keep false positives at zero.
const SQL_NEEDLES: &[(&str, &str)] = &[
    ("rusqlite::", "rusqlite API"),
    ("Connection::open", "opening a database connection"),
    ("prepare_cached", "preparing a statement"),
    ("execute_batch", "executing a batch of statements"),
    ("PRAGMA ", "PRAGMA statement"),
    ("CREATE TABLE", "DDL"),
    ("ALTER TABLE", "DDL"),
    ("INSERT INTO", "DML"),
    ("UPDATE ", "DML"),
    ("DELETE FROM", "DML"),
    ("SELECT ", "query"),
];

/// Does this manifest declare `dependency` in any dependency table?
fn declares_dependency(manifest: &Path, dependency: &str) -> bool {
    let Ok(text) = support::read_text(manifest) else {
        return false;
    };
    let mut lines = text.lines();
    let mut in_dependency_table = false;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_dependency_table = trimmed.starts_with("[dependencies")
                || trimmed.starts_with("[dev-dependencies")
                || trimmed.starts_with("[build-dependencies")
                || trimmed.starts_with("[target.");
            if trimmed.starts_with("[target.") {
                in_dependency_table = trimmed.contains("dependencies");
            }
            continue;
        }
        if !in_dependency_table {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        let key = key.trim_matches('"');
        if key == dependency || key.starts_with(&format!("{dependency}.")) {
            return true;
        }
    }
    false
}

/// Every `src/**/*.rs` file of every workspace member.
fn crate_sources(workspace: &Workspace) -> Vec<SourceFile> {
    let mut files = Vec::new();
    for package in &workspace.packages {
        let Ok(paths) = support::walk_files(&package.dir.join("src"), &[".rs"]) else {
            continue;
        };
        for path in paths {
            if let Ok(source) = SourceFile::load(path) {
                files.push(source);
            }
        }
    }
    files
}

// --------------------------------------------------------------------------- //
// check-globals
// --------------------------------------------------------------------------- //

/// Red line 4: no in-process mutable global state. Scans for `static mut`,
/// `Lazy<Mutex|RwLock|DashMap>`, `OnceCell`-held mutables, and
/// `lazy_static!`-declared mutables. `// allow-global: <reason>` on the
/// declaration (or the line above) silences a hit, and the reason is echoed in
/// the report so a reviewer sees every exception.
pub fn check_globals(root: &Path) -> Report {
    let mut report = Report::new("check-globals");
    let workspace = match Workspace::load(root) {
        Ok(workspace) => workspace,
        Err(error) => {
            report.push(Finding::global(error));
            return report;
        }
    };

    for source in crate_sources(&workspace) {
        if relative_to_rust(root, &source.path).starts_with(CHECKER_PATH) {
            continue;
        }
        report.scanned += 1;
        let (findings, allowed) = scan_globals(&source);
        for reason in allowed {
            report.note(format!("{}: {reason}", support::display_path(&source.path)));
        }
        report.extend(findings);
    }

    report.note(format!(
        "{} crate source file(s) scanned for process globals",
        report.scanned
    ));
    report
}

/// Scan one source file for mutable process globals.
///
/// Returns `(findings, notes)`: `notes` lists every `// allow-global: <reason>`
/// exemption that was honoured, so the report shows a reviewer exactly which
/// globals exist even when the check passes.
fn scan_globals(source: &SourceFile) -> (Vec<Finding>, Vec<String>) {
    let mut findings = Vec::new();
    let mut allowed: Vec<String> = Vec::new();
    let lines: Vec<&str> = source.text.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let lineno = index + 1;
        if line.trim_start().starts_with("//") {
            continue;
        }
        let Some((needle, explanation)) = GLOBAL_PATTERNS
            .iter()
            .find(|(pattern, _)| line.contains(pattern))
        else {
            continue;
        };
        if let Some(reason) = allowed_global(&lines, index) {
            allowed.push(format!(
                "{lineno}: allowed global ({reason}) - {explanation}"
            ));
            continue;
        }
        findings.push(Finding::at(
            &source.path,
            lineno,
            format!(
                "`{}` stores mutable state in a process global ({explanation}). \
                 Keep business state in runtime.db through the tasks API; a pure cache belongs in the \
                 module struct. If this one is genuinely required, add `// allow-global: <reason>` and get \
                 it reviewed (06 red line 4).",
                needle.trim()
            ),
        ));
    }
    (findings, allowed)
}

/// Patterns that indicate in-process mutable global state.
const GLOBAL_PATTERNS: &[(&str, &str)] = &[
    ("static mut ", "`static mut`"),
    ("Lazy<Mutex<", "`Lazy<Mutex<...>>`"),
    ("Lazy<RwLock<", "`Lazy<RwLock<...>>`"),
    ("Lazy<DashMap<", "`Lazy<DashMap<...>>`"),
    ("lazy_static!", "`lazy_static!` block"),
    ("OnceLock<Mutex<", "`OnceLock<Mutex<...>>`"),
    ("OnceCell<Mutex<", "`OnceCell<Mutex<...>>`"),
    ("static ref ", "`static ref` inside `lazy_static!`"),
];

/// Look for `// allow-global: <reason>` on the line or the one above it.
fn allowed_global(lines: &[&str], index: usize) -> Option<String> {
    for offset in [Some(index), index.checked_sub(1)] {
        let Some(offset) = offset else { continue };
        let Some(line) = lines.get(offset) else {
            continue;
        };
        if let Some(position) = line.find("// allow-global:") {
            let reason = line[position + "// allow-global:".len()..].trim();
            if !reason.is_empty() {
                return Some(reason.to_string());
            }
        }
    }
    None
}

// --------------------------------------------------------------------------- //
// check-owners
// --------------------------------------------------------------------------- //

/// Red line 1 + red line 6: every path under `rust/` belongs to exactly one lane
/// from `07-workstreams.md` section 1, every `Cargo.toml` on disk is a workspace
/// member, every member has one, and every module/plugin crate root carries
/// `#![forbid(unsafe_code)]`.
pub fn check_owners(root: &Path) -> Report {
    let mut report = Report::new("check-owners");

    // Cargo already parsed the manifest for us; a metadata read needs no second
    // TOML parser and cannot disagree with what the build will use.
    let workspace = match Workspace::load(root) {
        Ok(workspace) => workspace,
        Err(error) => {
            report.push(Finding::global(error));
            return report;
        }
    };

    let lanes = lanes(&workspace, root, &mut report);
    if lanes.is_empty() {
        report.push(Finding::global(
            "no ownership table found: expected `[workspace.metadata.mediatree.lanes]` in rust/Cargo.toml \
             or `.github/CODEOWNERS`",
        ));
        return report;
    }

    // 1. Every top-level entry under rust/ is covered by a lane.
    let rust = support::rust_dir(root);
    let entries = match std::fs::read_dir(&rust) {
        Ok(entries) => entries,
        Err(error) => {
            report.push(Finding::in_file(
                &rust,
                format!("cannot read the workspace root: {error}"),
            ));
            return report;
        }
    };
    let mut checked_paths = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "target" || name.starts_with('.') && name != ".gitignore" {
            continue;
        }
        let relative = format!("rust/{name}");
        let is_dir = entry.path().is_dir();
        let probe = if is_dir {
            format!("{relative}/")
        } else {
            relative.clone()
        };
        checked_paths += 1;
        if lane_for(&lanes, &probe).is_some() {
            continue;
        }
        // A container directory (`crates/`, `services/`, `modules/`, `plugins/`,
        // `tools/`) holds one directory per crate, each with its own lane. The
        // container is owned transitively: it may be unowned only while every
        // child is owned, so a new crate cannot appear in an unowned slot.
        if is_dir && CONTAINER_DIRS.contains(&name.as_str()) {
            let children = std::fs::read_dir(entry.path()).map(|entries| {
                entries
                    .flatten()
                    .map(|child| child.file_name().to_string_lossy().to_string())
                    .collect::<Vec<_>>()
            });
            let mut unowned_children = Vec::new();
            for child in children.unwrap_or_default() {
                if child == "target" || child.starts_with('.') {
                    continue;
                }
                let child_probe = format!("{probe}{child}/");
                if lane_for(&lanes, &child_probe).is_none() {
                    unowned_children.push(child);
                }
            }
            if unowned_children.is_empty() {
                continue;
            }
            unowned_children.sort();
            report.push(Finding::in_file(
                &entry.path(),
                format!(
                    "`{probe}` contains {} which no lane owns. Add each one to \
                     `[workspace.metadata.mediatree.lanes]` in rust/Cargo.toml (07-workstreams.md section 1).",
                    unowned_children.join(", ")
                ),
            ));
            continue;
        }
        report.push(Finding::in_file(
            &entry.path(),
            format!(
                "`{probe}` is not covered by any lane. Add it to `[workspace.metadata.mediatree.lanes]` \
                 in rust/Cargo.toml with the card that owns it (07-workstreams.md section 1)."
            ),
        ));
    }

    // 2. Every Cargo.toml under rust/ is a member, and every member has one.
    let member_manifests: BTreeSet<PathBuf> = workspace
        .packages
        .iter()
        .map(|package| canonical(&package.manifest_path))
        .collect();
    let all_manifests = match support::walk_files(&rust, &["Cargo.toml"]) {
        Ok(files) => files,
        Err(error) => {
            report.push(Finding::in_file(
                &rust,
                format!("cannot walk the workspace: {error}"),
            ));
            return report;
        }
    };
    let root_manifest = canonical(&workspace.root_manifest());
    for manifest in &all_manifests {
        report.scanned += 1;
        let resolved = canonical(manifest);
        // A crate that declares its own `[workspace]` table is a separate
        // workspace root, not a member of this one. Adding it to `members`
        // would make cargo fail with "multiple workspace roots found", so it is
        // legitimately absent by construction. `rust/tools/contract-harness`
        // (A10) is the first such crate: it is a standalone tool with its own
        // lock file, built and tested from its own directory.
        if support::is_workspace_root(&resolved) {
            report.notes.push(format!(
                "{} is a separate workspace root, so it is not a member",
                manifest.display()
            ));
            continue;
        }
        // rust/Cargo.toml *is* the workspace, so it is never one of its members.
        if resolved != root_manifest && !member_manifests.contains(&resolved) {
            report.push(Finding::in_file(
                manifest,
                "a Cargo.toml exists here but the crate is not in `[workspace] members` in rust/Cargo.toml. \
                 Add it in the same commit as the crate (see the member list comments there).",
            ));
        }
        let relative = relative_to_rust(root, manifest.parent().unwrap_or(manifest));
        if let Some(lane) = lane_for(&lanes, &relative) {
            report.note(format!("{relative} -> lane {lane}"));
        }
    }
    for package in &workspace.packages {
        if !all_manifests
            .iter()
            .any(|manifest| canonical(manifest) == canonical(&package.manifest_path))
        {
            report.push(Finding::in_file(
                &package.manifest_path,
                format!(
                    "{} is listed as a workspace member but its Cargo.toml is missing",
                    package.name
                ),
            ));
        }
    }

    // 3. Placeholder directories keep explaining themselves.
    for placeholder in placeholder_readmes(root) {
        if !placeholder.is_file() {
            report.push(Finding::in_file(
                &placeholder,
                "the placeholder README of a planned directory disappeared; it names the card that owns it",
            ));
        }
    }

    // 4. Red line 6: module and plugin crate roots must forbid unsafe code.
    let module_like: Vec<&Package> = workspace
        .under("rust/modules/")
        .chain(workspace.under("rust/plugins/"))
        .collect();
    for package in &module_like {
        report.scanned += 1;
        for target in package
            .targets
            .iter()
            .filter(|target| target.kind.iter().any(|k| k == "lib" || k == "bin"))
        {
            let Ok(source) = SourceFile::load(target.src_path.clone()) else {
                report.push(Finding::in_file(
                    &target.src_path,
                    format!(
                        "{} names {} as a target but the file does not exist",
                        package.name, target.name
                    ),
                ));
                continue;
            };
            // Only the crate root has to carry the attribute; a `mod` tree
            // inherits it (red line 6 says "crate root file").
            if !source.text.contains("#![forbid(unsafe_code)]") {
                report.push(Finding::in_file(
                    &source.path,
                    "module/plugin crate root must declare `#![forbid(unsafe_code)]` (06 red line 6). \
                     Unsafe code may only live in the shared mt-* crates, with a safety argument.",
                ));
            }
        }
    }
    if module_like.is_empty() {
        report
            .note("no module or plugin crate exists yet, so red line 6 has nothing to check in C1");
    }

    report.note(format!(
        "{} top-level path(s) and {} Cargo.toml(s) checked against {} lane(s)",
        checked_paths,
        report.scanned,
        lanes.len()
    ));
    report
}

/// A lane id plus the path prefixes it owns.
type Lanes = BTreeMap<String, Vec<String>>;

/// The ownership table, read from `[workspace.metadata.mediatree.lanes]` via
/// `cargo metadata` (07-workstreams.md section 1).
///
/// Going through cargo instead of parsing TOML ourselves means multi-line arrays,
/// quoting and future table syntax need no maintenance here, and the table cannot
/// desynchronise from the manifest cargo actually loaded.
fn lanes(workspace: &Workspace, root: &Path, report: &mut Report) -> Lanes {
    let lanes: Lanes = workspace.lanes().into_iter().collect();
    for (lane, paths) in &lanes {
        report.note(format!("lane {lane}: {}", paths.join(" ")));
    }

    let codeowners = root.join(".github/CODEOWNERS");
    if codeowners.is_file() {
        report.note(".github/CODEOWNERS present: G4 wires the per-file owner comparison");
    } else {
        report.note(
            "`.github/CODEOWNERS` does not exist yet; the lane table in rust/Cargo.toml is the source of truth \
             until G4 adds it",
        );
    }
    lanes
}

/// Which lane owns `relative` (forward-slash, `rust/`-prefixed, directories end
/// with `/`)? Longest prefix wins, so a specific file can override a directory.
fn lane_for(lanes: &Lanes, relative: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for (lane, prefixes) in lanes {
        for prefix in prefixes {
            let matches = if prefix.ends_with('/') {
                relative.starts_with(prefix.as_str())
            } else {
                relative == prefix
            };
            if matches
                && best
                    .as_ref()
                    .map(|(len, _)| prefix.len() > *len)
                    .unwrap_or(true)
            {
                best = Some((prefix.len(), lane.clone()));
            }
        }
    }
    best.map(|(_, lane)| lane)
}

/// Planned-but-unbuilt directories, taken from the comment block in
/// `rust/Cargo.toml`, each of which must still carry its README.
fn placeholder_readmes(root: &Path) -> Vec<PathBuf> {
    const PLANNED: &[&str] = &[
        "crates/contracts",
        "crates/storage-api",
        "crates/sdk",
        "crates/mt-ipc",
        "crates/mt-proc",
        "crates/mt-net",
        "crates/mt-fs",
        "crates/mt-auth",
        "crates/mt-naming",
        "crates/mt-localmeta",
        "crates/mt-store",
        "services/host",
        "services/gateway",
        "services/storaged",
        "services/plugin-runner",
        "modules/catalog",
        "modules/user-state",
        "modules/scan",
        "modules/watcher",
        "modules/metadata",
        "modules/artwork",
        "modules/media-probe",
        "modules/playback",
        "modules/subtitles",
        "modules/backup",
        "modules/updater",
        "plugins/tmdb",
        "plugins/bangumi",
        "plugins/javdatabase",
        "plugins/examples/hello-scraper",
        "tools/contract-harness",
        "tools/fixture-gen",
    ];
    let rust = support::rust_dir(root);
    PLANNED
        .iter()
        .map(|path| rust.join(path).join("README.md"))
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

// --------------------------------------------------------------------------- //
// check-public
// --------------------------------------------------------------------------- //

/// Red line: the public allowlist is frozen in the gateway and must match
/// `contracts/routes.yaml`. Reads the contract for real (`crate::yaml`), then
/// cross-checks the gateway's own copy once it exists.
pub fn check_public(root: &Path) -> Report {
    let mut report = Report::new("check-public");
    let contract_path = root.join("contracts/routes.yaml");
    let contract = match RouteContract::load(&contract_path) {
        Ok(contract) => contract,
        Err(findings) => {
            report.extend(findings);
            return report;
        }
    };
    report.scanned += contract.routes.len();
    report.extend(routes::validate_public_allowlist(&contract));

    // Printable summary of what the gateway must freeze (C5).
    let mut expected: Vec<String> = routes::EXPECTED_PUBLIC_ROUTES
        .iter()
        .map(|(method, path)| format!("{method} {path}"))
        .collect();
    expected.sort();
    for signature in &expected {
        report.note(format!("public: {signature}"));
    }
    let mut static_paths: Vec<String> = contract
        .static_public
        .iter()
        .map(|entry| format!("{} ({})", entry.path, entry.match_kind))
        .collect();
    static_paths.sort();
    for path in &static_paths {
        report.note(format!("static public: {path}"));
    }

    // When the gateway lands (C5) its allowlist is a Rust table in this file;
    // compare it against the contract rather than trusting a copy-paste.
    let gateway_allowlist = support::rust_dir(root).join("services/gateway/src/allowlist.rs");
    if gateway_allowlist.is_file() {
        report.note(
            "gateway allowlist table found: comparing its entries with contracts/routes.yaml",
        );
        match SourceFile::load(gateway_allowlist.clone()) {
            Ok(source) => {
                let declared = public_entries_in(&source.text);
                let expected_set: BTreeSet<(String, String)> = contract
                    .public_routes()
                    .map(|route| (route.method.clone(), route.path.clone()))
                    .collect();
                for entry in expected_set.difference(&declared) {
                    report.push(Finding::in_file(
                        &gateway_allowlist,
                        format!("`{} {}` is public in the contract but missing from the gateway allowlist", entry.0, entry.1),
                    ));
                }
                for entry in declared.difference(&expected_set) {
                    report.push(Finding::in_file(
                        &gateway_allowlist,
                        format!(
                            "`{} {}` is in the gateway allowlist but is not `auth: public` in the contract (ADR-007: \
                             a module may never declare its own route public)",
                            entry.0, entry.1
                        ),
                    ));
                }
            }
            Err(error) => report.push(Finding::in_file(
                &gateway_allowlist,
                format!("cannot read: {error}"),
            )),
        }
    } else {
        report.note(
            "gateway crate not built yet (C5); its allowlist table is checked once it exists",
        );
    }

    report
}

/// Extract `(method, path)` pairs from a gateway allowlist table.
///
/// The table is expected to be written as one `("GET", "/api/health")` tuple per
/// entry (C5 owns the exact shape). Anything else is ignored, which keeps this
/// check from failing on formatting rather than on content.
fn public_entries_in(text: &str) -> BTreeSet<(String, String)> {
    const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"];
    let mut entries = BTreeSet::new();
    let mut cursor = 0;
    while let Some(open) = text[cursor..].find('(').map(|offset| cursor + offset) {
        let close = match text[open..].find(')') {
            Some(offset) => open + offset,
            None => break,
        };
        let inner = &text[open + 1..close];
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 2 {
            let method = parts[0].trim_matches(['"', '\'']);
            let path = parts[1].trim_matches(['"', '\'']);
            if METHODS.contains(&method) && path.starts_with('/') {
                entries.insert((method.to_string(), path.to_string()));
            }
        }
        cursor = close + 1;
    }
    entries
}

// --------------------------------------------------------------------------- //
// check-routes
// --------------------------------------------------------------------------- //

/// The module manifests (`module.json`, `03-contracts.md` section 2) must declare
/// exactly the routes `contracts/routes.yaml` assigns to that module, and the
/// contract must satisfy the structural rules and ADR-013 counts.
pub fn check_routes(root: &Path) -> Report {
    let mut report = Report::new("check-routes");
    let contract_path = root.join("contracts/routes.yaml");
    let contract = match RouteContract::load(&contract_path) {
        Ok(contract) => contract,
        Err(findings) => {
            report.extend(findings);
            return report;
        }
    };
    report.note(format!(
        "contract: {}  schema: {:?}  contract_version: {:?}  baseline: {:?}",
        support::display_path(&contract.path),
        contract.schema,
        contract.contract_version,
        contract.baseline_commit
    ));
    report.scanned += contract.routes.len();
    report.extend(routes::validate(&contract));
    // Blocking for the contract owner, not for this workspace: see the doc comment
    // on routes::audit_duplicate_keys.
    for finding in routes::audit_duplicate_keys(&contract) {
        report.warn(finding);
    }

    let native = match routes::load_native(&root.join("contracts/routes-native.yaml")) {
        Ok(rows) => rows,
        Err(findings) => {
            report.extend(findings);
            return report;
        }
    };
    report.scanned += native.len();
    let by_owner = contract.by_owner();
    let mut expected = ExpectedRoutes::new();
    let frozen = contract.routes.iter().map(DeclaredRow::from);
    for row in frozen.chain(native) {
        let (method, path) = (row.method, row.path);
        let duplicate = format!("duplicate route {method} {path}");
        let rows = expected.entry(row.owner).or_default();
        if rows.insert((method, path), row.fields).is_some() {
            report.push(Finding::global(duplicate));
        }
    }
    let mut notes: Vec<String> = Vec::new();
    for (owner, routes) in &by_owner {
        notes.push(format!(
            "{owner}: {} rows / {} handler functions",
            routes.len(),
            contract.handler_function_count_of(owner)
        ));
    }
    for note in notes {
        report.note(note);
    }
    report.note(format!(
        "totals: {} rows, {} handler functions, {} public rows",
        contract.routes.len(),
        contract.handler_function_count(),
        contract.public_routes().count()
    ));

    // Module manifests are produced by C2 (schema) and E cards (content). Until
    // one exists there is nothing to cross-check, which is correct for C1.
    let manifests = module_manifests(root);
    if manifests.is_empty() {
        report.note("no module.json manifests yet (C2 defines the schema, E cards fill it in); nothing to cross-check");
        return report;
    }
    for manifest in manifests {
        report.scanned += 1;
        report.extend(check_one_manifest(&manifest, &expected));
    }
    report
}

/// Find every `module.json` under `rust/` (the manifest is shipped next to the
/// module binary, `03-contracts.md` section 2).
fn module_manifests(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let roots = ["rust/modules", "rust/plugins", "rust/services"];
    for relative in roots {
        let dir = root.join(relative);
        let Ok(files) = support::walk_files(&dir, &["module.json"]) else {
            continue;
        };
        found.extend(files);
    }
    found.sort();
    found
}

/// By owner, then by method and path: the other fields of the route.
type ExpectedRoutes = BTreeMap<String, BTreeMap<(String, String), serde_json::Value>>;

fn check_one_manifest(manifest: &Path, by_owner: &ExpectedRoutes) -> Vec<Finding> {
    match support::read_text(manifest) {
        Ok(text) => check_manifest_text(manifest, &text, by_owner),
        Err(error) => vec![Finding::in_file(manifest, format!("cannot read: {error}"))],
    }
}

fn check_manifest_text(manifest: &Path, text: &str, by_owner: &ExpectedRoutes) -> Vec<Finding> {
    let mut findings = Vec::new();
    let document: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => return vec![Finding::in_file(manifest, format!("invalid JSON: {error}"))],
    };

    let module_id = match document.get("id").and_then(|value| value.as_str()) {
        Some(id) => id,
        None => {
            return vec![Finding::in_file(
                manifest,
                "manifest has no `id` (03-contracts.md section 2)",
            )]
        }
    };

    // `kind` decides whether routes are expected at all.
    let kind = document
        .get("kind")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if !matches!(kind, "native-module" | "core-service") {
        return vec![Finding::in_file(
            manifest,
            format!(
                "`{module_id}`: kind `{kind}` does not own public routes; only native-module and core-service do \
                 (03-contracts.md section 2)"
            ),
        )];
    }

    let declared: BTreeMap<(String, String), &serde_json::Value> = document
        .get("routes")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|route| {
            let method = route.get("method")?.as_str()?.to_string();
            let path = route.get("path")?.as_str()?.to_string();
            Some(((method, path), route))
        })
        .collect();

    let expected = by_owner.get(module_id).cloned().unwrap_or_default();

    if expected.is_empty() {
        // CCR-005: a `core-service` may legitimately own no public routes
        // (storaged is the internal writer, plugin-runner speaks only UDS), so a
        // manifest that declares no routes and whose id is absent from
        // routes.yaml is consistent rather than a mistake. A manifest that
        // declares routes while the contract assigns it none is still a
        // finding, because that would be a route the gateway cannot honour.
        if declared.is_empty() {
            return findings;
        }
        findings.push(Finding::in_file(
            manifest,
            format!("`{module_id}` is not an owner in contracts/routes.yaml but declares {} route(s); check the module id against 02-architecture.md", declared.len()),
        ));
        return findings;
    }
    if declared.is_empty() {
        findings.push(Finding::in_file(
            manifest,
            format!("`{module_id}` declares no routes, but the contract assigns it {} (03-contracts.md section 1)", expected.len()),
        ));
        return findings;
    }

    for (method, path) in expected.keys() {
        if !declared.contains_key(&(method.clone(), path.clone())) {
            findings.push(Finding::in_file(
                manifest,
                format!("`{module_id}` is missing `{method} {path}` from its `routes` (host refuses to activate it)"),
            ));
        }
    }
    for (key @ (method, path), route) in &declared {
        let Some(wanted) = expected.get(key) else {
            findings.push(Finding::in_file(
                manifest,
                format!(
                    "`{module_id}` declares `{method} {path}`, which the contract does not assign to it. \
                     A module may never add its own route (03-contracts.md section 1)."
                ),
            ));
            continue;
        };
        for (field, wanted) in wanted.as_object().into_iter().flatten() {
            let given = route.get(field).unwrap_or(&serde_json::Value::Null);
            if given != wanted {
                findings.push(Finding::in_file(
                    manifest,
                    format!(
                        "`{module_id}` declares `{method} {path}` with {field} {given}, \
                         but the contract says {wanted}"
                    ),
                ));
            }
        }
    }
    findings
}

// --------------------------------------------------------------------------- //
// tests
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn repo() -> PathBuf {
        support::repo_root().expect("repo root")
    }

    #[test]
    fn repository_passes_every_red_line_check() {
        for (name, report) in [
            ("check-deps", check_deps(&repo())),
            ("check-sql", check_sql(&repo())),
            ("check-globals", check_globals(&repo())),
            ("check-owners", check_owners(&repo())),
            ("check-public", check_public(&repo())),
            ("check-routes", check_routes(&repo())),
        ] {
            assert!(
                report.is_ok(),
                "{name} reported findings:\n{}",
                support::render_findings(&report.findings, 25)
            );
        }
    }

    /// Helper: build a [`SourceFile`] from an inline snippet, at a path that is
    /// outside the storage layer so the scanners actually look at it.
    fn source(path: &str, text: &str) -> SourceFile {
        SourceFile {
            path: repo().join(path),
            text: text.to_string(),
        }
    }

    #[test]
    fn a_manifest_must_repeat_every_field_of_its_routes() {
        let key = ("GET".to_string(), "/api/stream/{id}".to_string());
        let fields = json!({ "id": "a.stream", "auth": "media", "timeout_ms": 0, "stream": true });
        let expected = BTreeMap::from([("a".to_string(), BTreeMap::from([(key, fields)]))]);
        let check = |changed: Option<(&str, serde_json::Value)>| {
            let mut route = json!({ "id": "a.stream", "method": "GET", "path": "/api/stream/{id}",
                "auth": "media", "timeout_ms": 0, "stream": true });
            if let Some((field, value)) = changed {
                route[field] = value;
            }
            let text = json!({ "id": "a", "kind": "native-module", "routes": [route] });
            check_manifest_text(Path::new("module.json"), &text.to_string(), &expected)
        };
        assert!(check(None).is_empty());
        for (field, value) in [
            ("id", json!("a.other")),
            ("auth", json!("app")),
            ("timeout_ms", json!(120_000)),
            ("stream", json!(false)),
        ] {
            let findings = check(Some((field, value)));
            assert_eq!(findings.len(), 1, "{field}: {findings:?}");
            assert!(findings[0].message.contains(field), "{findings:?}");
        }
    }

    #[test]
    fn check_sql_flags_rusqlite_use_in_a_module() {
        let file = source(
            "rust/modules/catalog/src/lib.rs",
            "use rusqlite::Connection;\n\nfn load() {\n    let conn = Connection::open(\"x.db\").unwrap();\n}\n",
        );
        let findings = scan_sql_lines(&file);
        let rendered: String = findings
            .iter()
            .map(|finding| finding.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            findings.len(),
            2,
            "expected the `use` line and the Connection::open line:\n{rendered}"
        );
        assert!(rendered.contains("rusqlite::"), "{rendered}");
        assert!(rendered.contains("Connection::open"), "{rendered}");
        assert!(rendered.contains("red line 3"), "{rendered}");
        // Physical line numbers, so a reviewer can jump straight there.
        assert_eq!(findings[0].line, Some(1));
        assert_eq!(findings[1].line, Some(4));
    }

    #[test]
    fn check_sql_flags_raw_sql_literals() {
        let file = source(
            "rust/services/gateway/src/main.rs",
            "let rows = conn.prepare(\"SELECT id FROM movies\")?;\n",
        );
        let findings = scan_sql_lines(&file);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(
            findings[0].message.contains("query"),
            "{}",
            findings[0].message
        );
    }

    #[test]
    fn check_sql_ignores_comments_and_clean_code() {
        let commented = source(
            "rust/modules/scan/src/lib.rs",
            "// do not use rusqlite::Connection here\n// INSERT INTO movies ...\nfn clean() -> u32 { 1 }\n",
        );
        assert!(
            scan_sql_lines(&commented).is_empty(),
            "comments must not be findings: {:?}",
            scan_sql_lines(&commented)
        );
        let clean = source(
            "rust/modules/catalog/src/lib.rs",
            "fn list(movies: &[Movie]) -> usize { movies.len() }\n",
        );
        assert!(scan_sql_lines(&clean).is_empty());
    }

    #[test]
    fn check_globals_flags_static_mut_and_lazy_locks() {
        let file = source(
            "rust/modules/catalog/src/state.rs",
            "static mut CACHE: Vec<u8> = Vec::new();\nstatic REGISTRY: Lazy<Mutex<HashMap<String, u8>>> = Lazy::new(Default::default);\n",
        );
        let (findings, allowed) = scan_globals(&file);
        assert!(allowed.is_empty());
        assert_eq!(
            findings.len(),
            2,
            "expected both declarations flagged: {findings:?}"
        );
        assert!(findings[0].message.contains("static mut"));
        assert!(findings[1].message.contains("Lazy<Mutex<"));
        assert!(findings[0].message.contains("allow-global"));
    }

    #[test]
    fn check_globals_honours_a_reasoned_exemption() {
        let file = source(
            "rust/services/host/src/metrics.rs",
            "// allow-global: single metrics registry, no business state\nstatic REGISTRY: Lazy<Mutex<Registry>> = Lazy::new(Default::default);\n",
        );
        let (findings, allowed) = scan_globals(&file);
        assert!(
            findings.is_empty(),
            "an exemption with a reason must pass: {findings:?}"
        );
        assert_eq!(allowed.len(), 1);
        assert!(allowed[0].contains("single metrics registry"));
    }

    #[test]
    fn check_globals_rejects_an_exemption_without_a_reason() {
        let file = source(
            "rust/modules/catalog/src/state.rs",
            "// allow-global:\nstatic mut COUNTER: u32 = 0;\n",
        );
        let (findings, allowed) = scan_globals(&file);
        assert_eq!(findings.len(), 1, "an empty reason is not an exemption");
        assert!(allowed.is_empty());
    }

    #[test]
    fn allow_global_marker_needs_a_reason() {
        let lines = [
            "// allow-global: metrics registry",
            "static mut COUNTER: u32 = 0;",
        ];
        assert_eq!(
            allowed_global(&lines, 1).as_deref(),
            Some("metrics registry")
        );
        let empty = ["// allow-global:", "static mut COUNTER: u32 = 0;"];
        assert_eq!(allowed_global(&empty, 1), None);
    }

    #[test]
    fn lane_lookup_prefers_the_longest_prefix() {
        let mut lanes: Lanes = BTreeMap::new();
        lanes.insert("C".to_string(), vec!["rust/".to_string()]);
        lanes.insert("A".to_string(), vec!["rust/crates/contracts/".to_string()]);
        assert_eq!(lane_for(&lanes, "rust/xtask/").as_deref(), Some("C"));
        assert_eq!(
            lane_for(&lanes, "rust/crates/contracts/").as_deref(),
            Some("A")
        );
        assert_eq!(lane_for(&lanes, "rust/Cargo.toml").as_deref(), Some("C"));
    }

    #[test]
    fn manifests_detects_rusqlite() {
        let manifest = repo().join("rust/xtask/Cargo.toml");
        assert!(!declares_dependency(&manifest, "rusqlite"));
        let workspace = repo().join("rust/Cargo.toml");
        assert!(!declares_dependency(&workspace, "serde_json"));
    }

    #[test]
    fn public_entries_are_extracted_from_gateway_tables() {
        let text = r#"
            pub const PUBLIC: &[(&str, &str)] = &[
                ("GET", "/api/health"),
                ("GET", "/api/version"),
            ];
        "#;
        let entries = public_entries_in(text);
        assert!(entries.contains(&("GET".to_string(), "/api/health".to_string())));
        assert_eq!(entries.len(), 2);
    }
}
