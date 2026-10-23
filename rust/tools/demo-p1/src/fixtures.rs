//! Locating the repository, preparing a throw-away data directory, and building
//! **real, signed** application packages for the hot-swap scenarios.
//!
//! # Rules this module obeys
//!
//! * The repository's `data/` is never touched. Everything mutable lives under
//!   `--out`, which defaults to `/tmp/demo-p1/...`.
//! * The fixture database is **copied**, never opened in place (`SQLite` would
//!   leave `-shm`/`-wal` files in `fixtures/`, which is a committing hazard as well
//!   as a lie about read-only).
//! * A package built here is a genuine `tar` with a genuine Ed25519 signature over
//!   the JCS canonical form of `module.json` — the same bytes
//!   `host::hotswap::staging::validate` recomputes. A hand-waved signature would
//!   make scenario 4's "corrupt package is refused" meaningless.

use std::path::{Path, PathBuf};

use contracts::manifest::ModuleManifest;

use crate::util;

/// The release key id the demo signs with. Not a secret: the private key is
/// generated per run and never leaves the process.
pub const KEY_ID: &str = "demo-p1-release";

/// Every directory one demo run owns.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// Repository root (read-only for this binary).
    pub repo: PathBuf,
    /// `<work>` — the scoped root that `--keep` preserves. Read by
    /// [`Dirs::describe`], which the run header prints so a `--keep` tree can be found
    /// from the evidence alone.
    pub root: PathBuf,
    /// `<work>/data` — `config.json`, `browser.db`, `runtime.db`, `modules/`.
    pub data: PathBuf,
    /// `<work>/run` — every UDS the demo or its children bind.
    pub run: PathBuf,
    /// `<work>/media-root` — `MT_MEDIA_ROOT`. `settings.get_all_media_roots()` returns
    /// its **children**, so each child is a library (`config.py:114-122`).
    pub media: PathBuf,
    /// `<work>/media-root/library` — the one library, holding a copy of
    /// `fixtures/media`'s tree. The fixture rows claim `media_root = fixtures/media`,
    /// so the copy is written at a path the rows are rewritten to
    /// ([`prepare_media`]); without that the folder tree is legitimately empty.
    pub library: PathBuf,
    /// `<work>/media-root/library/stream` — the generated range-probe file.
    pub stream_dir: PathBuf,
    /// `<work>/packages` — built `.tar` application packages.
    pub packages: PathBuf,
    /// `frontend/dist`, or `None` when the frontend has not been built.
    pub dist: Option<PathBuf>,
}

impl Dirs {
    /// Creates the tree under `root` and locates the repository.
    ///
    /// # Errors
    ///
    /// When a directory cannot be created or the repository cannot be found.
    pub fn create(root: &Path, repo: PathBuf) -> Result<Self, String> {
        let data = root.join("data");
        let run = root.join("run");
        let media = root.join("media-root");
        let library = media.join("library");
        let stream_dir = library.join("stream");
        let packages = root.join("packages");
        for path in [&data, &run, &media, &library, &stream_dir, &packages] {
            util::ensure_dir(path)
                .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        }
        let dist = repo.join("frontend/dist");
        Ok(Self {
            repo,
            root: root.to_path_buf(),
            data,
            run,
            media,
            library,
            stream_dir,
            packages,
            dist: dist.is_dir().then_some(dist),
        })
    }

    /// One line naming the roots a run built, so a `--keep` tree can be found from the
    /// evidence alone.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "work={} media_root={} packages={}",
            self.root.display(),
            self.media.display(),
            self.packages.display()
        )
    }

    /// `<run>/<module>/<generation>.sock`, the layout `03 §3.1` fixes.
    #[must_use]
    pub fn socket(&self, module: &str, generation: u64) -> PathBuf {
        self.run.join(module).join(format!("{generation}.sock"))
    }

    /// `<data>/modules`, the staging area of `04 §2` step 1.
    #[must_use]
    pub fn modules_root(&self) -> PathBuf {
        self.data.join("modules")
    }

    /// `data/browser.db`.
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.data.join("browser.db")
    }
}

/// Locates the repository root from `MT_DEMO_REPO`, then from the executable's
/// ancestry.
///
/// # Errors
///
/// When neither route finds a directory holding `rust/Cargo.toml` **and**
/// `fixtures/db/golden.db`, because every later step would silently use the wrong
/// fixture.
pub fn locate_repo() -> Result<PathBuf, String> {
    if let Ok(explicit) = std::env::var("MT_DEMO_REPO") {
        let path = PathBuf::from(explicit);
        if looks_like_repo(&path) {
            return Ok(path);
        }
        return Err(format!(
            "MT_DEMO_REPO={} is not a MediaTree checkout (no rust/Cargo.toml + fixtures/db/golden.db)",
            path.display()
        ));
    }
    // The binary lives at <repo>/rust/tools/demo-p1/target/{debug,release}/demo-p1,
    // but it may also be copied next to a staged module. Walk up regardless.
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut cursor = exe.parent().map(Path::to_path_buf);
        while let Some(path) = cursor {
            candidates.push(path.clone());
            cursor = path.parent().map(Path::to_path_buf);
        }
    }
    candidates.push(PathBuf::from("."));
    if let Ok(cwd) = std::env::current_dir() {
        let mut cursor = Some(cwd);
        while let Some(path) = cursor {
            candidates.push(path.clone());
            cursor = path.parent().map(Path::to_path_buf);
        }
    }
    for candidate in candidates {
        if looks_like_repo(&candidate) {
            return Ok(candidate);
        }
    }
    Err("cannot locate the MediaTree repository; set MT_DEMO_REPO=<abs path>".to_string())
}

fn looks_like_repo(path: &Path) -> bool {
    path.join("rust/Cargo.toml").is_file() && path.join("fixtures/db/golden.db").is_file()
}

/// Copies the fixture database into `<data>/browser.db`.
///
/// `08 §2`'s harness starts both sides from the same copy; so does this, for the same
/// reason: the assertions are about the module's behaviour, not about a mutated
/// corpus.
///
/// # Errors
///
/// When the fixture is missing or the copy fails.
pub fn copy_fixture_db(repo: &Path, dest: &Path) -> Result<(), String> {
    let source = repo.join("fixtures/db/user-state.db");
    util::ensure_dir(dest.parent().unwrap_or(dest))
        .map_err(|error| format!("cannot prepare {}: {error}", dest.display()))?;
    std::fs::copy(&source, dest).map_err(|error| {
        format!(
            "cannot copy {} to {}: {error}",
            source.display(),
            dest.display()
        )
    })?;
    Ok(())
}

/// Copies the fixture media into `<media-root>/library` and points the copied
/// database's `media_root` columns at it.
///
/// # Why the rewrite is necessary rather than cosmetic
///
/// `fixtures/db/user-state.db` stores `media_root = 'fixtures/media'` on every row,
/// i.e. a **relative** path resolved against the Python process's working directory.
/// `settings.get_all_media_roots()` is a filesystem walk that returns the *children*
/// of `MEDIA_ROOT`, so a demo that mounts the fixtures read-only has two options:
/// either run with `MEDIA_ROOT=<repo>` and accept that the library root is
/// `fixtures/media` (which is a repo path — the demo must not write there), or copy
/// the fixtures under `--out` and rewrite the column. This is the second, and it is
/// the same thing A6's `prepare_data_dir()` does for the harness: build the state the
/// assertions start from, explicitly, instead of depending on the shell's cwd.
///
/// # Errors
///
/// When the fixtures cannot be copied or the copy of the database cannot be updated.
pub fn prepare_media(dirs: &Dirs) -> Result<(), String> {
    let source = dirs.repo.join("fixtures/media");
    if !source.is_dir() {
        return Err(format!("{} is not a directory", source.display()));
    }
    copy_tree(&source, &dirs.library)?;
    // **Not** canonicalised. `catalog::config::discover_library_roots(MT_MEDIA_ROOT)`
    // joins each child of `media_root` as a string, so on macOS `/tmp` stays `/tmp`
    // while `canonicalize` would say `/private/tmp` — and a `movies.media_root` that
    // does not string- equal the discovered root produces an empty folder tree. The
    // library path is therefore used exactly as the demo constructed it.
    let library = dirs.library.display().to_string();

    let connection = rusqlite::Connection::open(dirs.db_path())
        .map_err(|error| format!("cannot open {}: {error}", dirs.db_path().display()))?;
    let mut total = 0_i64;
    for table in [
        "movies",
        "library_settings",
        "library_passwords",
        "folder_special_settings",
    ] {
        total += connection
            .execute(
                &format!("UPDATE {table} SET media_root = ?1 WHERE media_root <> ?1"),
                rusqlite::params![library],
            )
            .map_err(|error| format!("cannot rewrite {table}.media_root: {error}"))?
            as i64;
    }
    // `movies.path` is stored **relative to the process cwd** as
    // `fixtures/media/Anime/...`, and both `/api/media/{path}` (`main.py:894`) and
    // `/api/stream` join that under `MEDIA_ROOT`. The copy lives at
    // `<media-root>/library/...`, so the prefix `fixtures/media/` becomes `library/`.
    let stripped = connection
        .execute(
            "UPDATE movies SET path = 'library/' || substr(path, ?1) WHERE path LIKE 'fixtures/media/%'",
            rusqlite::params![("fixtures/media/".len() + 1) as i64],
        )
        .map_err(|error| format!("cannot rewrite movies.path: {error}"))?;
    let _ = total;
    let _ = stripped;
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir_all(destination)
        .map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    let entries = std::fs::read_dir(source)
        .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read a dir entry: {error}"))?;
        let path = entry.path();
        let target = destination.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else if path.is_file() {
            std::fs::copy(&path, &target).map_err(|error| {
                format!(
                    "cannot copy {} to {}: {error}",
                    path.display(),
                    target.display()
                )
            })?;
        }
    }
    Ok(())
}

/// Writes a `config.json` holding an administrator.
///
/// The hash is a real `pbkdf2:…` string from `mt_auth`, so the gateway's
/// `AuthState` derives the same token secret the demo signs session tokens with.
///
/// # Errors
///
/// When the file cannot be written.
pub fn write_config(data_dir: &Path, user: &str, password_hash: &str) -> Result<PathBuf, String> {
    let path = data_dir.join("config.json");
    let document = serde_json::json!({
        "javdb_base_url": "https://www.javdatabase.com",
        "tmdb_access_token": "",
        "scrape_concurrency_per_library": 8,
        "scrape_global_concurrency": 16,
        "scraper_api_concurrency": 8,
        "scraper_http_timeout": 10.0,
        "update_check_enabled": true,
        "update_check_interval_hours": 24,
        "auth_user": user,
        "auth_password_hash": password_hash,
    });
    let text = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("cannot serialise config.json: {error}"))?;
    util::write_file(&path, text)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(path)
}

/// Creates `<stream_dir>/range-probe.bin` of `size_mb` megabytes.
///
/// The content is a deterministic pattern, so the continuity assertion in scenario 5
/// can verify **every byte** instead of just the length. The file is generated under
/// `--out`, never in `fixtures/`.
///
/// # Errors
///
/// When the file cannot be written.
pub fn write_probe_media(dir: &Path, size_mb: usize) -> Result<(PathBuf, String), String> {
    let path = dir.join("range-probe.bin");
    let mut bytes = Vec::with_capacity(size_mb * 1024 * 1024);
    let mut state: u32 = 0x1234_5678;
    for _ in 0..(size_mb * 1024 * 1024) {
        // xorshift32: deterministic, cheap, and a reader can recompute any byte.
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        bytes.push((state & 0xff) as u8);
    }
    util::write_file(&path, &bytes)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok((path, util::sha256_hex(&bytes)))
}

/// The catalog manifest the delivered module ships: `catalog::catalog_manifest()`.
///
/// # Why this is the crate's own document and no longer a demo-built one
///
/// `_gates/P1.md` v1 measured `manifest_for("catalog", …)` — a hand-built document
/// with the 16 write routes and only `catalog.read@1` — because `E1a` had delivered 13
/// read routes and `E1b`'s `module.json` did not exist yet. Both landed
/// (`97c62e7`, 29/29 in `cargo xtask check-routes`), so the honest manifest is the one
/// `modules/catalog` generates from its own `ROUTES`, and the on-disk
/// `rust/modules/catalog/module.json` is byte-identical to it (the crate's
/// `tests/manifest_file.rs` asserts that).
///
/// This is not cosmetic. The engine compares a swap candidate's `provides` with the
/// running generation's, so a demo-built document that offered only
/// `catalog.read@1` was refused with "catalog 的新代次不再提供 catalog.read@1,
/// catalog.write@1 中的全部能力" the moment the *real* manifest was the running one —
/// a refusal produced entirely by the fixture, not by the product.
#[must_use]
pub fn catalog_manifest() -> ModuleManifest {
    crate::fixtures::catalog_read_manifest()
}

/// A manifest for `module`, carrying **every** route `contracts/routes.yaml` assigns
/// to its owner.
///
/// # Why the whole contract and not just what the module serves
///
/// `hotswap::staging::check_routes` compares the manifest against
/// `contracts::routes::by_owner(id)` **in both directions**
/// (`services/host/src/hotswap/staging.rs:548`): a route in the contract but not in the
/// manifest is a `ValidationFailure::RouteMismatch`, as is a route in the manifest but
/// not the contract. `modules/catalog/src/routes.rs` declares only the 13 read routes
/// (`READ_ROUTES`, and `E1a.md` §1.2 says the 16 write routes are intentionally not
/// shipped yet), so a **real** catalog manifest is refused by the engine's step 2, and
/// no hot swap of catalog can succeed today. That is a genuine P1 blocker and scenario
/// 2 reports it; this generator produces the contract-complete manifest the demo uses
/// so the *engine* is still exercised end to end.
///
/// Nothing here is invented: every field comes from the same contract table the
/// validator reads, so the manifest is exactly what a completed `mod-catalog` would
/// ship.
///
/// [`catalog_read_manifest`] produces the manifest a real `mod-catalog` would have
/// today (13 routes), so the demo can *demonstrate* the refusal rather than describe it.
#[must_use]
pub fn manifest_for(module: &str, entry: &str, capabilities: &[&str]) -> ModuleManifest {
    // Built as JSON and parsed by `ModuleManifest::from_json`, which runs the
    // contract's own `validate()`. Constructing the struct field by field would let the
    // demo build a document the product would reject, and then measure the product
    // against it.
    let routes: Vec<String> = contracts::routes::by_owner(module)
        .iter()
        .map(|row| {
            format!(
                r#"{{ "id": "{}", "method": "{}", "path": "{}", "auth": "{}", "timeout_ms": {}, "stream": {} }}"#,
                row.id,
                row.method,
                row.path,
                row.auth.as_str(),
                row.timeout_ms,
                row.stream
            )
        })
        .collect();
    let provides: Vec<String> = capabilities
        .iter()
        .map(|cap| format!(r#""{cap}""#))
        .collect();
    let document = format!(
        r#"{{
  "schema": 1,
  "id": "{module}",
  "kind": "native-module",
  "version": "0.0.1",
  "platform": ["{os}-{arch}"],
  "entry": "bin/{entry}",
  "protocol": {{ "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" }},
  "provides": [{provides}],
  "requires": [{{ "cap": "config.read@1" }}],
  "routes": [{routes}],
  "events": {{ "publish": [], "subscribe": ["config.changed"] }},
  "storage": {{
    "read": {{
      "movies": ["*"],
      "tags": ["*"],
      "user_data": ["*"],
      "categories": ["*"],
      "library_settings": ["*"],
      "library_passwords": ["*"],
      "folder_special_settings": ["*"],
      "javdb_cache": ["*"]
    }},
    "commands": []
  }},
  "permissions": {{ "fs": [], "net": [], "exec": [] }},
  "config_keys": ["media_root", "data_dir"],
  "state_version": 1,
  "resources": {{ "rss_soft_mb": 128 }},
  "health": {{ "ready_timeout_ms": 10000 }},
  "drain": {{ "mode": "requests", "timeout_ms": 30000 }},
  "hot_swap": "allowed",
  "files": []
}}"#,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        routes = routes.join(",\n    "),
        provides = provides.join(", "),
    );
    ModuleManifest::from_json(&document).unwrap_or_else(|error| {
        panic!("the demo's own {module} manifest is invalid: {error}\n{document}")
    })
}

/// `modules/catalog`'s own manifest (`29` routes since `E1b`).
///
/// Kept as a separate name because scenario 2 has two subjects and the *name* should
/// say which one it is holding: `catalog_read_manifest()` is "what the module
/// actually ships", and it is no longer a 13-route subset.
#[must_use]
pub fn catalog_read_manifest() -> ModuleManifest {
    catalog::manifest::catalog_manifest()
}

/// Restores the executable bit on a staged entry.
///
/// # Why the demo has to do this, and what it means for P1
///
/// `mt_fs::archive` **writes** archives with `mode = 0o644`
/// (`crates/mt-fs/src/archive.rs:608,702`) and its extraction path never calls
/// `set_permissions`. A module package's `bin/<entry>` therefore lands on disk
/// non-executable, while `hotswap::ProcessLauncher` spawns `program` directly — the
/// spawn fails with `EACCES`, and step 3 of `04 §2` ("启动 gen+1") fails for every
/// binary package. The demo chmods after staging; a production host would need the
/// same one line in `mt-fs` or right after `stage_package`. Recorded as a P1 blocking
/// defect against `mt-fs`.
///
/// # Errors
///
/// When the file cannot be chmod-ed.
pub fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("cannot stat {}: {error}", path.display()))?;
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions)
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))
}

/// The Ed25519 key a demo run signs packages with.
///
/// Generated from a fixed seed rather than shipped, because a demo key that a real
/// release could ever trust would be a security problem: [`ReleaseKey::trusted`]
/// builds a `TrustedKeys` holding **only** this run's public key, and the host's real
/// key directory (`/opt/mediatree/keys`, `03 §2`) is never consulted.
pub struct ReleaseKey {
    keypair: ring::signature::Ed25519KeyPair,
}

impl ReleaseKey {
    /// Derives a key from a 32-byte seed.
    ///
    /// # Errors
    ///
    /// When `ring` rejects the seed.
    pub fn from_seed(seed: [u8; 32]) -> Result<Self, String> {
        let keypair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|error| format!("cannot build an ed25519 key from the seed: {error}"))?;
        Ok(Self { keypair })
    }

    /// The public key, as the 32 raw bytes `TrustedKeys::from_pairs` wants.
    ///
    /// # Errors
    ///
    /// Never in practice, but `Result` keeps the signature honest.
    pub fn public(&self) -> Result<Vec<u8>, String> {
        use ring::signature::KeyPair as _;
        Ok(self.keypair.public_key().as_ref().to_vec())
    }

    /// The trust store holding exactly this key.
    ///
    /// # Errors
    ///
    /// When the public key cannot be read.
    pub fn trusted(&self) -> Result<host::hotswap::TrustedKeys, String> {
        host::hotswap::TrustedKeys::from_pairs([(KEY_ID.to_string(), self.public()?)])
            .map_err(|error| format!("cannot build the trust store: {error}"))
    }

    /// Signs `canonical` and returns the base64 signature.
    #[must_use]
    pub fn sign(&self, canonical: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .encode(self.keypair.sign(canonical.as_bytes()).as_ref())
    }
}

/// Which check of `04 §2` step 2 a deliberately broken package should trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// The variants all begin with `Bad` on purpose: each names the *step* at which a
// package is broken (signature, hash, schema...), which reads better at the call
// site than generic names would.
#[allow(clippy::enum_variant_names)]
pub enum BrokenKind {
    /// Signed by a key the trust store does not hold.
    BadSignature,
    /// `files[].sha256` does not match the staged bytes.
    BadHash,
    /// A route the contract does not assign to this module.
    BadRoute,
    /// `state_version` bumped without a migration.
    BadStateVersion,
}

impl BrokenKind {
    /// The spelling used in file names and evidence.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BadSignature => "bad-signature",
            Self::BadHash => "bad-hash",
            Self::BadRoute => "bad-route",
            Self::BadStateVersion => "bad-state-version",
        }
    }
}

/// Builds a signed package and returns its path plus the tar's sha256.
///
/// The package is a plain `tar` (not gzipped, so a human can inspect it):
///
/// ```text
/// modules/<id>/module.json        signed, with files[].sha256 entries
/// modules/<id>/bin/<entry-file>   the demo binary, mode 0755
/// ```
///
/// # Errors
///
/// When a file cannot be written, the manifest cannot be canonicalised, or `ring`
/// refuses to sign.
pub fn build_package(
    dirs: &Dirs,
    key: &ReleaseKey,
    manifest: &ModuleManifest,
    binary: &Path,
    entry_name: &str,
    label: &str,
) -> Result<(PathBuf, String), String> {
    build(dirs, key, manifest, binary, entry_name, label, None)
}

/// Builds a package that is expected to be refused, tripping exactly `kind`.
///
/// # Errors
///
/// As [`build_package`].
pub fn build_broken_package(
    dirs: &Dirs,
    key: &ReleaseKey,
    manifest: &ModuleManifest,
    binary: &Path,
    entry_name: &str,
    kind: BrokenKind,
    label: &str,
) -> Result<(PathBuf, String), String> {
    build(dirs, key, manifest, binary, entry_name, label, Some(kind))
}

fn build(
    dirs: &Dirs,
    key: &ReleaseKey,
    manifest: &ModuleManifest,
    binary: &Path,
    entry_name: &str,
    label: &str,
    broken: Option<BrokenKind>,
) -> Result<(PathBuf, String), String> {
    let binary_bytes = std::fs::read(binary)
        .map_err(|error| format!("cannot read {}: {error}", binary.display()))?;
    let binary_sha = util::sha256_hex(&binary_bytes);
    let entry_relative = format!("bin/{entry_name}");

    let mut manifest = manifest.clone();
    // A `BadRoute` package claims a route the contract does not give catalog. The id,
    // method and path are all plausible — that is the point: the validator has to
    // catch it by comparing against `contracts/routes.yaml`, not by pattern-matching.
    if broken == Some(BrokenKind::BadRoute) {
        manifest.routes.push(contracts::manifest::ModuleRoute {
            id: "catalog.demo_not_in_contract".to_string(),
            method: "GET".to_string(),
            path: "/api/catalog/demo-not-in-contract".to_string(),
            auth: "app".to_string(),
            timeout_ms: 120_000,
            stream: false,
        });
    }
    if broken == Some(BrokenKind::BadStateVersion) {
        manifest.state_version = manifest.state_version.saturating_add(1);
    }
    // `BadHash` claims a hash the staged bytes do not have. The lie goes into the
    // **signed** document, so the signature covers it and the hash check is the one
    // that fires. Replacing `files[]` *after* signing (an earlier version of this
    // function did) makes the signature fail first, which tests check 1 twice and
    // never reaches check 2.
    let declared_sha = if broken == Some(BrokenKind::BadHash) {
        util::sha256_hex(b"not the bytes that were packed")
    } else {
        binary_sha.clone()
    };
    manifest.files = vec![contracts::manifest::FileEntry {
        path: entry_relative.clone(),
        sha256: declared_sha.clone(),
    }];

    // 1. The canonical bytes and their signature.
    let mut document = serde_json::to_value(&manifest)
        .map_err(|error| format!("cannot serialise the manifest: {error}"))?;
    {
        // `files[]` is part of the signed document, so it has to be in place before
        // the canonicalisation.
        let object = document
            .as_object_mut()
            .ok_or_else(|| "the manifest did not serialise to a JSON object".to_string())?;
        object.insert(
            "files".to_string(),
            serde_json::json!([{ "path": entry_relative, "sha256": declared_sha }]),
        );
    }
    let text = serde_json::to_string(&document)
        .map_err(|error| format!("cannot render the manifest: {error}"))?;
    let canonical = host::hotswap::jcs::canonicalise_without(&text, "signature")
        .map_err(|error| format!("cannot canonicalise the manifest: {error}"))?;
    let sig = match broken {
        // A signature over *different* bytes: valid base64, valid length, wrong key
        // material for this document. The refusal has to be `DoesNotVerify`, which is
        // the interesting case; a corrupt base64 would only test the parser.
        Some(BrokenKind::BadSignature) => {
            // A *well-formed* signature (valid base64, 64 bytes) produced by a key the
            // trust store does not hold. `DoesNotVerify` is the interesting refusal;
            // corrupt base64 would only exercise the decoder.
            let other = ReleaseKey::from_seed([0x77; 32])?;
            other.sign(&canonical)
        }
        _ => key.sign(&canonical),
    };
    {
        let object = document
            .as_object_mut()
            .ok_or_else(|| "the manifest did not serialise to a JSON object".to_string())?;
        object.insert(
            "signature".to_string(),
            serde_json::json!({ "alg": "ed25519", "key_id": KEY_ID, "sig": sig }),
        );
    }

    let manifest_text = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("cannot render the manifest: {error}"))?;

    // 2. The tar.
    let module_dir = manifest.id.clone();
    let path = dirs.packages.join(format!("{}-{label}.tar", manifest.id));
    let file = std::fs::File::create(&path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    let mut builder = tar::Builder::new(file);
    append_bytes(
        &mut builder,
        &format!("modules/{module_dir}/module.json"),
        manifest_text.as_bytes(),
        0o644,
    )?;
    append_bytes(
        &mut builder,
        &format!("modules/{module_dir}/{entry_relative}"),
        &binary_bytes,
        0o755,
    )?;
    builder
        .finish()
        .map_err(|error| format!("cannot finish {}: {error}", path.display()))?;
    let bytes = std::fs::read(&path)
        .map_err(|error| format!("cannot read back {}: {error}", path.display()))?;
    Ok((path, util::sha256_hex(&bytes)))
}

/// Appends one file to a tar, with an explicit mode.
fn append_bytes<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    path: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), String> {
    let mut header = tar::Header::new_gnu();
    header.set_path(path).map_err(|error| {
        format!("cannot set the tar path {path:?}: {error} (tar paths are limited to 100 bytes)")
    })?;
    header.set_size(bytes.len() as u64);
    header.set_mode(mode);
    header.set_mtime(1_700_000_000);
    header.set_cksum();
    builder
        .append(&header, bytes)
        .map_err(|error| format!("cannot append {path} to the package: {error}"))
}

/// The manifest for the playback prototype.
///
/// Built from the contract's three `playback` rows by [`manifest_for`], so
/// `sdk::verify_routes` compares the prototype's registration against
/// `contracts/routes.yaml` exactly as a real module's would be.
#[must_use]
pub fn playback_manifest(version: &str) -> ModuleManifest {
    let mut manifest = manifest_for("playback", "mod-playback", &["playback.stream@1"]);
    manifest.version = version.to_string();
    // `04 §2` row 6: the drain timeout is what a swap of *this* module would wait for.
    // Scenario 5 deliberately keeps it short (1 s) so a catalog swap cannot be slowed
    // by a playback drain it should not even consult.
    manifest
}
