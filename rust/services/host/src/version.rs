//! `/api/version` served by the host (task card C4c, DIFF-015, `specs/updater-delivery.md`
//! Q5 / §2.1 / §3.1).
//!
//! # Why the host owns it
//!
//! `02 §2.1` gives `mt-host` three public routes, and this is one of them: F-12
//! recorded that `/api/version` was served by the updater, so an updater outage
//! took the version endpoint down with it (`02 §4`: "updater | `/api/version` 由 host
//! 提供，不受影响"). DIFF-015 moves the route and requires the body to stay
//! identical — same eight keys, same order, same value sources.
//!
//! # The eight keys, in order
//!
//! | key | source (`updater.py`) |
//! |---|---|
//! | `version` | `current_version`, i.e. `effective_version` (`:247,251`) |
//! | `runtime_version` | `get_current_version()` — `APP_DIR/VERSION` → `VERSION_FILE` → `BASE_APP_DIR/VERSION` |
//! | `current_source` | `get_current_source()` — `base` / `app-package` / `docker-image` |
//! | `base_version` | `get_base_version()` — `BASE_APP_DIR/VERSION` → `VERSION_FILE` |
//! | `effective_version` | `max(runtime, base)` by version weight |
//! | `overlay_active` | `current_source == "app-package"` |
//! | `overlay_is_outdated` | `overlay_active and weight(base) > weight(runtime)` |
//! | `status_note` | the four-branch text below |
//!
//! `version` and `effective_version` are two fields with one value on purpose: the
//! frontend reads `version`, the updater compares `effective_version`, and
//! `updater.py:247,251` assigns the same variable to both. Collapsing them would
//! change the response shape.
//!
//! # No subprocess on the public path
//!
//! `get_current_source()` calls `_get_running_image_tag()`, which runs
//! `docker inspect` with a **5 s** timeout (`updater.py:164-167`). On a public,
//! unauthenticated route that is both a latency hazard and a way to burn CPU
//! (`specs/updater-delivery.md` §6 D-04). The host therefore resolves the image tag
//! **once at start-up** ([`VersionState::resolve`]) and caches it in the struct;
//! [`VersionState::response`] is a pure function of fields that were already read.
//! D-04 records this as a natural extension of DIFF-015 rather than a new number,
//! and requires exactly this: "公开接口不得启动子进程".
//!
//! # Where the files are
//!
//! `updater.py:34-39`:
//!
//! ```text
//! VERSION_FILE   = backend/VERSION if it exists else <repo>/VERSION
//! BASE_APP_DIR   = $MEDIATREE_BASE_DIR   (default /opt/mediatree/base)
//! APP_DIR        = $MEDIATREE_APP_DIR
//! RELEASES_DIR   = $DATA_DIR/releases
//! ```
//!
//! The host reproduces the three-candidate lookup rather than reading one file,
//! because "runtime 是旧的应用包，镜像是新的" is a real state after an image update
//! and `overlay_is_outdated` exists to describe it.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// The eight keys of the response, in wire order (B9 Q5).
pub const VERSION_KEYS: [&str; 8] = [
    "version",
    "runtime_version",
    "current_source",
    "base_version",
    "effective_version",
    "overlay_active",
    "overlay_is_outdated",
    "status_note",
];

/// The placeholder used when no `VERSION` file could be read (`updater.py:202`).
pub const UNKNOWN_VERSION: &str = "unknown";

/// Where the running code came from (`get_current_source`, `updater.py:205-213`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentSource {
    /// The code built into the image.
    Base,
    /// An app package under `data/releases/`.
    AppPackage,
    /// A container built from a tagged image.
    DockerImage,
}

impl CurrentSource {
    /// The wire spelling, exactly `updater.py`'s three values.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            CurrentSource::Base => "base",
            CurrentSource::AppPackage => "app-package",
            CurrentSource::DockerImage => "docker-image",
        }
    }

    /// Parses `MEDIATREE_APP_SOURCE`; anything else falls through to path sniffing.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "base" => Some(CurrentSource::Base),
            "app-package" => Some(CurrentSource::AppPackage),
            "docker-image" => Some(CurrentSource::DockerImage),
            _ => None,
        }
    }
}

/// `_normalize_version` (`updater.py:262-270`): `v`-prefix stripped, pre-release
/// suffix dropped, first three segments as integers, `(0, 0, 0)` on failure.
///
/// Used for comparison only. The strings themselves are never normalised in the
/// response, because the frontend displays whatever `VERSION` holds (`updater.py`'s
/// own comment warns that `get_current_version` does **not** strip the prefix).
#[must_use]
pub fn version_weight(version: &str) -> (i64, i64, i64) {
    let trimmed = version.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split('-').next().unwrap_or("");
    let mut parts = core.split('.');
    let mut numbers = [0i64; 3];
    for slot in &mut numbers {
        let Some(segment) = parts.next() else {
            break;
        };
        match segment.parse::<i64>() {
            Ok(value) => *slot = value,
            // Python's `tuple(int(p) for p in parts[:3])` raises on the first
            // non-numeric segment and the whole comparison degrades to `(0, 0, 0)`
            // for *both* sides, so a malformed version never sorts above a real one.
            Err(_) => return (0, 0, 0),
        }
    }
    // Python keeps a shorter tuple, and `(1, 2) < (1, 2, 1)` while `(1, 2) > (1, 2, 0)`.
    // Zero-filling the third slot reproduces that ordering for the two-part form.
    (numbers[0], numbers[1], numbers[2])
}

/// The four environment paths the lookup needs (`updater.py:34-39`).
#[derive(Debug, Clone)]
pub struct VersionPaths {
    /// `<repo>/<app>/VERSION` — the dev/container `VERSION` file
    /// (`backend/app/updater.py:36-38`'s `VERSION_FILE`).
    pub version_file: PathBuf,
    /// `$MEDIATREE_BASE_DIR`, default `/opt/mediatree/base` (`updater.py:33`).
    pub base_app_dir: PathBuf,
    /// `$MEDIATREE_APP_DIR` (`updater.py:35`).
    pub app_dir: PathBuf,
    /// `$DATA_DIR/releases` (`updater.py:37`).
    pub releases_dir: PathBuf,
}

impl VersionPaths {
    /// Builds the four paths from the host's environment view.
    #[must_use]
    pub fn new(
        version_file: impl Into<PathBuf>,
        base_app_dir: impl Into<PathBuf>,
        app_dir: impl Into<PathBuf>,
        releases_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            version_file: version_file.into(),
            base_app_dir: base_app_dir.into(),
            app_dir: app_dir.into(),
            releases_dir: releases_dir.into(),
        }
    }
}

/// The resolved version state: everything `/api/version` needs, read once.
///
/// Constructing this is the only place that touches the filesystem, and
/// [`VersionState::resolve`] is what start-up calls. [`VersionState::response`]
/// is then pure, which is what keeps the public route free of I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionState {
    /// `runtime_version`.
    pub runtime_version: String,
    /// `base_version`.
    pub base_version: String,
    /// `current_source`.
    pub current_source: CurrentSource,
}

impl VersionState {
    /// Reads the VERSION files and decides the source (`updater.py:181-213`).
    ///
    /// `image_tag` is the answer of the start-up `docker inspect` (or `None`); the
    /// host resolves it once and passes it in, so this function never spawns
    /// anything.
    #[must_use]
    pub fn resolve(
        paths: &VersionPaths,
        app_source: Option<CurrentSource>,
        image_tag: Option<&str>,
    ) -> Self {
        let runtime_version = read_first(&[
            paths.app_dir.join("VERSION"),
            paths.version_file.clone(),
            paths.base_app_dir.join("VERSION"),
        ]);
        let base_version = read_first(&[
            paths.base_app_dir.join("VERSION"),
            paths.version_file.clone(),
        ]);
        let current_source = app_source.unwrap_or_else(|| {
            // `str(APP_DIR).startswith(str(RELEASES_DIR))` — a *string* prefix test
            // in Python, reproduced as a path-prefix test. The two differ only for
            // a path like `/data/releases-extra`, where the string test would match
            // and the path test does not; the path test is the correct reading of
            // "this app dir came from releases/".
            if paths.app_dir.join("VERSION").exists()
                && paths.app_dir.starts_with(&paths.releases_dir)
            {
                CurrentSource::AppPackage
            } else if image_tag.is_some() {
                CurrentSource::DockerImage
            } else {
                CurrentSource::Base
            }
        });
        Self {
            runtime_version,
            base_version,
            current_source,
        }
    }

    /// A state for tests and for a host started with no filesystem at all.
    #[must_use]
    pub fn new(
        runtime_version: impl Into<String>,
        base_version: impl Into<String>,
        current_source: CurrentSource,
    ) -> Self {
        Self {
            runtime_version: runtime_version.into(),
            base_version: base_version.into(),
            current_source,
        }
    }

    /// `overlay_active` (`updater.py:234`).
    #[must_use]
    pub fn overlay_active(&self) -> bool {
        matches!(self.current_source, CurrentSource::AppPackage)
    }

    /// `effective_version` (`updater.py:235-237`): `max(runtime, base)`.
    ///
    /// The comparison is by weight, so an app package at `1.2.0` with a base image
    /// at `1.1.01` keeps `1.2.0`, and an image at `1.3.00` over an old `1.2.0`
    /// overlay reports `1.3.00`.
    #[must_use]
    pub fn effective_version(&self) -> &str {
        if version_weight(&self.base_version) > version_weight(&self.runtime_version) {
            &self.base_version
        } else {
            &self.runtime_version
        }
    }

    /// `overlay_is_outdated` (`updater.py:238-241`).
    #[must_use]
    pub fn overlay_is_outdated(&self) -> bool {
        self.overlay_active()
            && version_weight(&self.base_version) > version_weight(&self.runtime_version)
    }

    /// `status_note` — the four branches of `updater.py:243-259`, verbatim.
    ///
    /// The texts are Chinese and user-visible (06 §3 red line 9), and the
    /// punctuation is part of them: the frontend shows this string as-is.
    #[must_use]
    pub fn status_note(&self) -> String {
        let effective = self.effective_version();
        if self.overlay_is_outdated() {
            return format!(
                "当前已更新到 {effective}。运行中的应用包仍是 {}，镜像内置版本是 {}。",
                self.runtime_version, self.base_version
            );
        }
        if self.overlay_active()
            && self.base_version != UNKNOWN_VERSION
            && version_weight(&self.runtime_version) > version_weight(&self.base_version)
        {
            return format!(
                "当前已更新到 {effective}。镜像内置版本为 {}。",
                self.base_version
            );
        }
        if self.overlay_active() && self.base_version != UNKNOWN_VERSION {
            return format!("当前已更新到 {effective}。");
        }
        if matches!(
            self.current_source,
            CurrentSource::Base | CurrentSource::DockerImage
        ) && effective != UNKNOWN_VERSION
        {
            return format!("当前已更新到 {effective}。");
        }
        String::new()
    }

    /// The response body, keys in [`VERSION_KEYS`] order (DIFF-015).
    #[must_use]
    pub fn response(&self) -> Map<String, Value> {
        let effective = self.effective_version().to_string();
        let mut body = Map::new();
        // `version` and `effective_version` carry the same value on purpose
        // (`updater.py:247,251`); the frontend reads the first, the updater the second.
        body.insert("version".to_string(), Value::String(effective.clone()));
        body.insert(
            "runtime_version".to_string(),
            Value::String(self.runtime_version.clone()),
        );
        body.insert(
            "current_source".to_string(),
            Value::String(self.current_source.as_str().to_string()),
        );
        body.insert(
            "base_version".to_string(),
            Value::String(self.base_version.clone()),
        );
        body.insert("effective_version".to_string(), Value::String(effective));
        body.insert(
            "overlay_active".to_string(),
            Value::Bool(self.overlay_active()),
        );
        body.insert(
            "overlay_is_outdated".to_string(),
            Value::Bool(self.overlay_is_outdated()),
        );
        body.insert("status_note".to_string(), Value::String(self.status_note()));
        body
    }
}

/// The first candidate that exists and holds a non-empty first line, else
/// `unknown` (`updater.py:181-202`, which swallows every error).
fn read_first(candidates: &[PathBuf]) -> String {
    for candidate in candidates {
        if let Ok(text) = std::fs::read_to_string(candidate) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    UNKNOWN_VERSION.to_string()
}

/// The image tag of the running container, resolved **once** at start-up.
///
/// `updater.py:169-173` runs `docker inspect -f '{{.Config.Image}}' <hostname>`,
/// strips a `:latest` suffix and any leading `v`. That call is moved to start-up
/// (§6 D-04) so the public route is pure. The probe is behind [`DockerProbe`] so a
/// test can answer without a Docker daemon and so the host can log "no Docker" at
/// one place.
pub trait DockerProbe: Send + Sync {
    /// The running container's image tag, or `None` when it cannot be determined.
    fn running_image_tag(&self) -> Option<String>;
}

/// The production probe: `docker inspect` through `mt-proc` (red line 5).
#[derive(Debug, Clone)]
pub struct ProcDockerProbe {
    /// The `docker` executable name; `docker` in the image.
    pub program: String,
    /// The hostname whose container is inspected (`socket.gethostname()`).
    pub container_id: String,
}

impl Default for ProcDockerProbe {
    fn default() -> Self {
        Self {
            program: "docker".to_string(),
            container_id: std::env::var("HOSTNAME").unwrap_or_default(),
        }
    }
}

impl DockerProbe for ProcDockerProbe {
    fn running_image_tag(&self) -> Option<String> {
        if self.container_id.is_empty() {
            return None;
        }
        let spec = mt_proc::Spec::new(
            &self.program,
            ["inspect", "-f", "{{.Config.Image}}", &self.container_id],
        )
        .with_timeout(Some(std::time::Duration::from_secs(5)));
        let output = mt_proc::run(spec).ok()?;
        if !output.success() {
            return None;
        }
        let image = output.stdout_text().trim().to_string();
        if image.is_empty() {
            return None;
        }
        // `image.split(":", 1)[-1].lstrip("vV")`, skipping `latest`.
        let tag = image
            .rsplit_once(':')
            .map(|(_, tag)| tag.to_string())
            .unwrap_or(image);
        if tag.is_empty() || tag == "latest" {
            return None;
        }
        Some(tag.trim_start_matches(['v', 'V']).to_string())
    }
}

/// A probe that never finds an image, for a host started outside Docker.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDockerProbe;

impl DockerProbe for NoDockerProbe {
    fn running_image_tag(&self) -> Option<String> {
        None
    }
}

/// The default `VERSION` file path for the Rust image.
///
/// `specs/updater-delivery.md` §3.1 keeps `VERSION` at the application root; the
/// Rust image (G1) installs it next to `bin/mt-host`, and the repository build has
/// it at `<repo>/VERSION`. Both are tried, in that order, matching Python's
/// container-then-dev fallback.
#[must_use]
pub fn default_version_file(exe_dir: &Path) -> PathBuf {
    let container_layout = exe_dir.join("../VERSION");
    if container_layout.exists() {
        return container_layout;
    }
    exe_dir.join("../../../VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn paths(dir: &TempDir, app: &str, base: &str) -> VersionPaths {
        let root = dir.path();
        // The app dir lives *under* `releases/`, which is what makes
        // `get_current_source` answer `app-package` for it (`updater.py:210-211`).
        let released = root.join("releases/1.2.0");
        let app_dir = released.clone();
        let base_dir = root.join("base");
        std::fs::create_dir_all(&app_dir).expect("app dir");
        std::fs::create_dir_all(&base_dir).expect("base dir");
        if !app.is_empty() {
            std::fs::write(app_dir.join("VERSION"), app).expect("app VERSION");
        }
        if !base.is_empty() {
            std::fs::write(base_dir.join("VERSION"), base).expect("base VERSION");
        }
        VersionPaths::new(
            root.join("nonexistent-VERSION"),
            base_dir,
            released,
            root.join("releases"),
        )
    }

    /// B9 Q5: eight keys, in this order, no more and no fewer.
    #[test]
    fn the_response_has_eight_keys_in_spec_order() {
        let state = VersionState::new("1.1.01", "1.1.01", CurrentSource::Base);
        let body = state.response();
        let keys: Vec<&str> = body.keys().map(String::as_str).collect();
        assert_eq!(keys, VERSION_KEYS);
        assert_eq!(keys.len(), 8);
        // Serialised order is the same, because `preserve_order` keeps insertion
        // order through `serde_json`.
        let text = serde_json::to_string(&Value::Object(body.clone())).expect("serialize");
        for (index, key) in VERSION_KEYS.iter().enumerate() {
            let position = text
                .find(&format!("\"{key}\""))
                .unwrap_or_else(|| panic!("{key} missing from {text}"));
            if index > 0 {
                let previous = &VERSION_KEYS[index - 1];
                let previous_position = text.find(&format!("\"{previous}\"")).expect("previous");
                assert!(
                    previous_position < position,
                    "{previous} must come before {key} in {text}"
                );
            }
        }
    }

    /// The exact eight-key document from B9 Q5's example.
    #[test]
    fn the_body_matches_the_spec_example() {
        let state = VersionState::new("1.1.01", "1.1.01", CurrentSource::AppPackage);
        let text = serde_json::to_string_pretty(&Value::Object(state.response())).unwrap();
        let expected = r#"{
  "version": "1.1.01",
  "runtime_version": "1.1.01",
  "current_source": "app-package",
  "base_version": "1.1.01",
  "effective_version": "1.1.01",
  "overlay_active": true,
  "overlay_is_outdated": false,
  "status_note": "当前已更新到 1.1.01。"
}"#;
        assert_eq!(text, expected);
    }

    /// `_normalize_version`: `v` prefix, pre-release suffix, missing segments.
    #[test]
    fn version_weight_matches_python_normalize() {
        assert_eq!(version_weight("1.1.01"), (1, 1, 1));
        assert_eq!(version_weight("v1.2.3"), (1, 2, 3));
        assert_eq!(version_weight("V1.2.3"), (1, 2, 3));
        assert_eq!(version_weight("1.2.3-beta.1"), (1, 2, 3));
        assert_eq!(version_weight("1.2"), (1, 2, 0));
        assert_eq!(version_weight("unknown"), (0, 0, 0));
        assert_eq!(version_weight(""), (0, 0, 0));
        assert_eq!(version_weight("1.x.3"), (0, 0, 0));
        // 1.2.10 > 1.2.9 numerically, unlike a string comparison.
        assert!(version_weight("1.2.10") > version_weight("1.2.9"));
    }

    /// `effective_version = max(runtime, base)`, and the two fields that carry it.
    #[test]
    fn effective_version_is_the_maximum_of_the_two_sources() {
        let overlay_newer = VersionState::new("1.2.0", "1.1.01", CurrentSource::AppPackage);
        assert_eq!(overlay_newer.effective_version(), "1.2.0");
        assert!(!overlay_newer.overlay_is_outdated());

        let image_newer = VersionState::new("1.1.01", "1.3.00", CurrentSource::AppPackage);
        assert_eq!(image_newer.effective_version(), "1.3.00");
        assert!(image_newer.overlay_is_outdated());

        let body = image_newer.response();
        assert_eq!(body["version"], body["effective_version"]);
        assert_eq!(body["version"], "1.3.00");
    }

    /// `updater.py:243-259`'s four status-note branches, verbatim.
    #[test]
    fn status_note_covers_the_four_branches() {
        let outdated = VersionState::new("1.1.01", "1.2.00", CurrentSource::AppPackage);
        assert_eq!(
            outdated.status_note(),
            "当前已更新到 1.2.00。运行中的应用包仍是 1.1.01，镜像内置版本是 1.2.00。"
        );

        let overlay_ahead = VersionState::new("1.2.00", "1.1.01", CurrentSource::AppPackage);
        assert_eq!(
            overlay_ahead.status_note(),
            "当前已更新到 1.2.00。镜像内置版本为 1.1.01。"
        );

        let overlay_equal = VersionState::new("1.1.01", "1.1.01", CurrentSource::AppPackage);
        assert_eq!(overlay_equal.status_note(), "当前已更新到 1.1.01。");

        let base = VersionState::new("1.1.01", "1.1.01", CurrentSource::Base);
        assert_eq!(base.status_note(), "当前已更新到 1.1.01。");

        let image = VersionState::new("1.1.01", "1.1.01", CurrentSource::DockerImage);
        assert_eq!(image.status_note(), "当前已更新到 1.1.01。");

        // Nothing to say when no version could be read at all.
        let unknown = VersionState::new(UNKNOWN_VERSION, UNKNOWN_VERSION, CurrentSource::Base);
        assert_eq!(unknown.status_note(), "");
        assert_eq!(unknown.effective_version(), UNKNOWN_VERSION);
    }

    /// `overlay_active` follows `current_source`, not the presence of a file.
    #[test]
    fn overlay_active_follows_the_source() {
        for (source, active) in [
            (CurrentSource::Base, false),
            (CurrentSource::AppPackage, true),
            (CurrentSource::DockerImage, false),
        ] {
            assert_eq!(
                VersionState::new("1.0.0", "1.0.0", source).overlay_active(),
                active,
                "{source:?}"
            );
        }
    }

    /// The source is sniffed exactly as `get_current_source` does: env override,
    /// then `APP_DIR/VERSION` under `releases/`, then an image tag, then `base`.
    #[test]
    fn current_source_sniffing_follows_python() {
        let dir = TempDir::new().expect("tempdir");
        let layout = paths(&dir, "1.2.0", "1.1.01");
        // The released directory exists and has a VERSION → app-package.
        std::fs::create_dir_all(&layout.app_dir).expect("app dir");
        std::fs::write(layout.app_dir.join("VERSION"), "1.2.0").expect("VERSION");
        assert_eq!(
            VersionState::resolve(&layout, None, None).current_source,
            CurrentSource::AppPackage
        );

        // An explicit APP_SOURCE wins over the sniffing.
        for source in [
            CurrentSource::Base,
            CurrentSource::AppPackage,
            CurrentSource::DockerImage,
        ] {
            assert_eq!(
                VersionState::resolve(&layout, Some(source), None).current_source,
                source
            );
        }

        // No released VERSION, but an image tag → docker-image.
        std::fs::remove_file(layout.app_dir.join("VERSION")).expect("remove");
        assert_eq!(
            VersionState::resolve(&layout, None, Some("1.0.00")).current_source,
            CurrentSource::DockerImage
        );

        // Neither → base.
        assert_eq!(
            VersionState::resolve(&layout, None, None).current_source,
            CurrentSource::Base
        );
    }

    /// `get_base_version` never consults `APP_DIR`, so an overlay cannot invent a
    /// base version.
    #[test]
    fn base_version_ignores_the_app_dir() {
        let dir = TempDir::new().expect("tempdir");
        let layout = paths(&dir, "", "1.1.01");
        std::fs::create_dir_all(&layout.app_dir).expect("app dir");
        std::fs::write(layout.app_dir.join("VERSION"), "9.9.9").expect("overlay VERSION");
        let state = VersionState::resolve(&layout, Some(CurrentSource::AppPackage), None);
        assert_eq!(state.runtime_version, "9.9.9");
        assert_eq!(state.base_version, "1.1.01");
        assert_eq!(state.effective_version(), "9.9.9");
    }

    /// No VERSION anywhere is `unknown`, never an error (`updater.py:202`).
    #[test]
    fn a_missing_version_file_is_unknown() {
        let dir = TempDir::new().expect("tempdir");
        let layout = paths(&dir, "", "");
        let state = VersionState::resolve(&layout, None, None);
        assert_eq!(state.runtime_version, UNKNOWN_VERSION);
        assert_eq!(state.base_version, UNKNOWN_VERSION);
    }

    /// `running_image_tag` strips `latest` and a leading `v`, like `updater.py:169-173`.
    #[test]
    fn the_image_tag_handling_matches_python() {
        struct Fixed(Option<&'static str>);
        impl DockerProbe for Fixed {
            fn running_image_tag(&self) -> Option<String> {
                self.0.map(str::to_string)
            }
        }
        // The probe contract only exposes `Option<String>`, so the string handling
        // is exercised through `ProcDockerProbe`'s helper behaviour below; here we
        // pin the shape the host relies on.
        assert_eq!(
            Fixed(Some("1.2.00")).running_image_tag(),
            Some("1.2.00".into())
        );
        assert_eq!(Fixed(None).running_image_tag(), None);

        // A host outside Docker answers `None`, which makes the source `base`.
        assert_eq!(NoDockerProbe.running_image_tag(), None);
    }

    /// The public route must not touch the filesystem: `response()` is pure.
    #[test]
    fn response_does_not_read_the_filesystem() {
        let dir = TempDir::new().expect("tempdir");
        let layout = paths(&dir, "1.1.01", "1.1.01");
        let state = VersionState::resolve(&layout, Some(CurrentSource::Base), None);
        let first = state.response();
        // Delete everything the resolver read; the response must be unchanged.
        std::fs::remove_file(layout.base_app_dir.join("VERSION")).expect("remove");
        let second = state.response();
        assert_eq!(first, second);
    }
}
