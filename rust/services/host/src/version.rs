//! Which version runs and which one the image contains: `/api/version`.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// In place of a version that cannot be read.
pub const UNKNOWN_VERSION: &str = "unknown";

/// Where the running application came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CurrentSource {
    /// The image.
    Base,
    /// A package under `data/releases/`.
    AppPackage,
    /// Python's answer without its entrypoint. This host always has the launcher instead.
    DockerImage,
}

/// Orders versions the way the updater does: the first three parts as decimal numbers
/// (DIFF-056), and `1.1` before `1.1.0`. One that is not a version comes first.
#[must_use]
pub fn weight(version: &str) -> Vec<u64> {
    let version = version.trim().trim_start_matches(['v', 'V']);
    let numbers = version.split('-').next().unwrap_or_default();
    let numbers = numbers.split('.').take(3).map(str::parse);
    let numbers: Result<Vec<u64>, _> = numbers.collect();
    numbers.unwrap_or_else(|_| vec![0; 3])
}

/// Read once at start-up: the public route must not touch the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionState {
    /// The running version.
    pub runtime_version: String,
    /// The version in the image.
    pub base_version: String,
    /// Where the running one came from.
    pub current_source: CurrentSource,
}

impl VersionState {
    /// The state with these versions.
    #[must_use]
    pub fn new(runtime: &str, base: &str, current_source: CurrentSource) -> Self {
        Self {
            runtime_version: runtime.to_string(),
            base_version: base.to_string(),
            current_source,
        }
    }

    /// Reads the `VERSION` files of the running application and of the image.
    #[must_use]
    pub fn read(app_dir: &Path, base_dir: &Path, current_source: CurrentSource) -> Self {
        let base = version_in(base_dir);
        let runtime = version_in(app_dir).or_else(|| base.clone());
        let known = |version: Option<String>| version.unwrap_or_else(|| UNKNOWN_VERSION.into());
        Self {
            runtime_version: known(runtime),
            base_version: known(base),
            current_source,
        }
    }

    fn overlay_active(&self) -> bool {
        self.current_source == CurrentSource::AppPackage
    }

    fn image_is_newer(&self) -> bool {
        weight(&self.base_version) > weight(&self.runtime_version)
    }

    /// The newer of the two, which is what users are shown.
    #[must_use]
    pub fn effective_version(&self) -> &str {
        if self.image_is_newer() {
            &self.base_version
        } else {
            &self.runtime_version
        }
    }

    fn status_note(&self) -> String {
        let (runtime, base) = (&self.runtime_version, &self.base_version);
        let effective = self.effective_version();
        let done = format!("当前已更新到 {effective}。");
        if !self.overlay_active() {
            return if effective == UNKNOWN_VERSION {
                String::new()
            } else {
                done
            };
        }
        if self.image_is_newer() {
            format!("{done}运行中的应用包仍是 {runtime}，镜像内置版本是 {base}。")
        } else if base == UNKNOWN_VERSION {
            String::new()
        } else if weight(runtime) > weight(base) {
            format!("{done}镜像内置版本为 {base}。")
        } else {
            done
        }
    }

    /// The body of `/api/version` (DIFF-015: served here, with the keys and their order
    /// unchanged).
    #[must_use]
    pub fn response(&self) -> Map<String, Value> {
        let effective = self.effective_version();
        let body = json!({
            "version": effective,
            "runtime_version": self.runtime_version,
            "current_source": self.current_source,
            "base_version": self.base_version,
            "effective_version": effective,
            "overlay_active": self.overlay_active(),
            "overlay_is_outdated": self.overlay_active() && self.image_is_newer(),
            "status_note": self.status_note(),
        });
        match body {
            Value::Object(body) => body,
            _ => Map::new(),
        }
    }
}

fn version_in(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("VERSION")).ok()?;
    let version = text.lines().next()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/golden/updater_delivery/updater.status_contract.json"
    ));

    /// DIFF-015: the route moved here from the updater; its body stays byte for byte.
    #[test]
    fn the_body_is_what_python_answers() {
        let golden: Value = serde_json::from_str(GOLDEN).expect("golden");
        let cases = golden["api_version_response"]["cases"].as_array();
        let cases = cases.expect("cases");
        assert_eq!(cases.len(), 2);
        for case in cases {
            let expected = &case["response"];
            let text = |key: &str| expected[key].as_str().expect("text");
            let source = serde_json::from_value(expected["current_source"].clone());
            let source = source.expect("source");
            let state = VersionState::new(text("runtime_version"), text("base_version"), source);
            let body = state.response();
            assert_eq!(&Value::Object(body.clone()), expected);
            let keys: Vec<&String> = body.keys().collect();
            assert_eq!(json!(keys), case["keys"]);
        }
    }

    #[test]
    fn the_note_tells_apart_what_an_update_changed() {
        let note = |runtime, base, source| VersionState::new(runtime, base, source).status_note();
        use CurrentSource::{AppPackage, Base, DockerImage};
        let ahead = "当前已更新到 1.2.00。镜像内置版本为 1.1.01。";
        assert_eq!(note("1.2.00", "1.1.01", AppPackage), ahead);
        let same = "当前已更新到 1.1.01。";
        assert_eq!(note("1.1.01", "1.1.01", AppPackage), same);
        assert_eq!(note("1.1.01", "1.1.01", DockerImage), same);
        assert_eq!(note(UNKNOWN_VERSION, UNKNOWN_VERSION, Base), "");
        assert_eq!(note("1.1.01", UNKNOWN_VERSION, AppPackage), "");
    }

    #[test]
    fn versions_are_compared_part_by_part() {
        let ascending = [
            "unknown", "1", "1.1", "1.1.0", "1.1.2", "1.1.10", "1.2-beta", "v2.0.0",
        ];
        for pair in ascending.windows(2) {
            assert!(weight(pair[0]) < weight(pair[1]), "{pair:?}");
        }
        assert_eq!(weight("1.2.3-beta.1"), weight("V1.2.3"));
        assert_eq!(weight("1.x.3"), weight(""));
    }

    #[test]
    fn a_missing_file_leaves_the_version_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (app, base) = (dir.path().join("app"), dir.path().join("base"));
        let read = || VersionState::read(&app, &base, CurrentSource::AppPackage);
        assert_eq!(read().runtime_version, UNKNOWN_VERSION);
        std::fs::create_dir_all(&app).expect("mkdir");
        std::fs::write(app.join("VERSION"), "9.9.9\n").expect("write");
        assert_eq!(read().runtime_version, "9.9.9");
        assert_eq!(read().base_version, UNKNOWN_VERSION);
    }
}
