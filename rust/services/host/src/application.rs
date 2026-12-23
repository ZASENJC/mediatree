//! The application directory: what there is to run.

use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

use contracts::manifest::{ModuleKind, ModuleManifest};

use crate::lifecycle::Policy;
use crate::supervisor::ModuleSpec;

/// Core services have no `module.json` on disk; theirs is part of this binary.
const STORAGED: &str = include_str!("../../storaged/module.json");
const GATEWAY: &str = include_str!("../../gateway/module.json");

/// `/opt/mediatree/base`, or an unpacked application package with the same layout.
#[derive(Debug, Clone)]
pub struct Application {
    root: PathBuf,
    version: String,
}

/// The modules of an application, and those that cannot be used, with the reason.
#[derive(Debug, Default)]
pub struct Discovery {
    /// Ordered by id.
    pub modules: Vec<ModuleSpec>,
    /// Id and reason. One broken module must not keep the others from starting.
    pub skipped: Vec<(String, String)>,
}

impl Application {
    /// The application in `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let version = std::fs::read_to_string(root.join("VERSION")).unwrap_or_default();
        let version = version.lines().next().unwrap_or_default().trim();
        Self {
            version: version.to_string(),
            root,
        }
    }

    /// The directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The writer of `browser.db`, which enters the built-in scrapers into it as enabled or
    /// not.
    ///
    /// # Errors
    ///
    /// Its program is missing.
    pub fn storaged(&self, builtin_scrapers: bool) -> Result<ModuleSpec, String> {
        let storaged = self.core_service(STORAGED)?;
        Ok(storaged.with_env(
            "ENABLE_BUILTIN_SCRAPER_PLUGINS",
            builtin_scrapers.to_string(),
        ))
    }

    /// The public HTTP server, listening on `listen`.
    ///
    /// # Errors
    ///
    /// Its program is missing.
    pub fn gateway(&self, listen: SocketAddr) -> Result<ModuleSpec, String> {
        let dist = self.root.join("frontend/dist");
        let gateway = self.core_service(GATEWAY)?;
        Ok(gateway
            .with_env("MT_DIST_DIR", dist.to_string_lossy())
            .with_env("MT_LISTEN", listen.to_string()))
    }

    fn core_service(&self, manifest: &str) -> Result<ModuleSpec, String> {
        let mut manifest = ModuleManifest::from_json(manifest)
            .map_err(|error| format!("内置清单无效：{error}"))?;
        self.stamp(&mut manifest);
        let program = program_in(&self.root, &manifest.entry)?;
        Ok(ModuleSpec::new(manifest, program, Policy::CoreService))
    }

    /// Everything in an application is released together. A module that failed in one
    /// version gets another chance in the next.
    fn stamp(&self, manifest: &mut ModuleManifest) {
        if !self.version.is_empty() {
            manifest.version.clone_from(&self.version);
        }
    }

    /// The program that hosts one scraper plugin, and tries out uploaded ones.
    #[must_use]
    pub fn plugin_runner(&self) -> PathBuf {
        self.root.join("bin/mt-plugin-runner")
    }

    /// The scraper plugins shipped with the application.
    #[must_use]
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }

    /// Reads `modules/<id>/module.json` for every module.
    #[must_use]
    pub fn modules(&self) -> Discovery {
        let mut discovery = Discovery::default();
        let modules = self.root.join("modules");
        for id in subdirectories(&modules) {
            match load(&id, &modules.join(&id)) {
                Ok(mut module) => {
                    self.stamp(&mut module.manifest);
                    discovery.modules.push(module);
                }
                Err(reason) => discovery.skipped.push((id, reason)),
            }
        }
        discovery
    }
}

fn load(id: &str, dir: &Path) -> Result<ModuleSpec, String> {
    let path = dir.join("module.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("无法读取 {}：{error}", path.display()))?;
    let manifest = ModuleManifest::from_json(&text)
        .map_err(|error| format!("{} 无效：{error}", path.display()))?;
    if manifest.id != id {
        return Err(format!("清单里的 id 是 {}，与目录名不一致", manifest.id));
    }
    if matches!(id, "host" | "storaged" | "gateway") || id.starts_with("plugin-") {
        return Err("这个 id 保留给平台自身".to_string());
    }
    // A module must not grant itself the exemptions of a core service.
    if manifest.kind != ModuleKind::NativeModule {
        return Err(format!("不支持的模块类型 {}", manifest.kind.as_str()));
    }
    let program = program_in(dir, &manifest.entry)?;
    Ok(ModuleSpec::new(manifest, program, Policy::Supervised))
}

/// The names of the directories in `parent`, sorted; none if it does not exist.
pub(crate) fn subdirectories(parent: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// `entry` below `dir`, refused unless it is an existing file inside it.
fn program_in(dir: &Path, entry: &str) -> Result<PathBuf, String> {
    let relative = Path::new(entry);
    let inside = relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !inside {
        return Err(format!("入口 {entry} 必须是目录内的相对路径"));
    }
    let program = dir.join(relative);
    if program.is_file() {
        Ok(program)
    } else {
        Err(format!("入口文件不存在：{}", program.display()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn document(id: &str, kind: &str, entry: &str) -> Value {
        json!({
            "schema": 1, "id": id, "kind": kind, "version": "1.2.00",
            "platform": ["linux-amd64"], "entry": entry,
            "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
            "provides": [], "requires": [],
            "routes": [{ "id": "x.demo", "method": "GET", "path": "/api/demo",
                         "auth": "app", "timeout_ms": 1000, "stream": false }],
            "events": { "publish": [], "subscribe": [] },
            "storage": { "read": {}, "commands": [] },
            "permissions": { "fs": [], "net": [], "exec": [] },
            "config_keys": [], "state_version": 1, "resources": { "rss_soft_mb": 64 },
            "health": { "ready_timeout_ms": 10000 },
            "drain": { "mode": "requests", "timeout_ms": 30000 },
            "hot_swap": "restart-only", "files": []
        })
    }

    /// A module with the given capabilities; a trailing `?` marks an optional one.
    pub(crate) fn spec(id: &str, provides: &[&str], requires: &[&str]) -> ModuleSpec {
        let mut document = document(id, "native-module", "bin/x");
        document["provides"] = json!(provides);
        document["requires"] = requires
            .iter()
            .map(|cap| json!({ "cap": cap.trim_end_matches('?'), "optional": cap.ends_with('?') }))
            .collect();
        let manifest = ModuleManifest::from_json(&document.to_string()).expect("manifest");
        ModuleSpec::new(manifest, "/bin/false", Policy::Supervised)
    }

    #[test]
    fn an_application_offers_its_core_services_and_usable_modules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write(&root.join("VERSION"), "1.2.00\n");
        write(&root.join("bin/mt-storaged"), "");
        write(&root.join("bin/mt-gateway"), "");
        for (id, kind, entry) in [
            ("scan", "native-module", "bin/mod-scan"),
            ("catalog", "native-module", "bin/mod-catalog"),
            ("storaged", "native-module", "bin/mod-storaged"),
            ("fake-core", "core-service", "bin/mod-fake-core"),
            ("escape", "native-module", "../catalog/bin/mod-catalog"),
            ("absent", "native-module", "bin/absent"),
        ] {
            let module = root.join("modules").join(id);
            let text = document(id, kind, entry).to_string();
            write(&module.join("module.json"), &text);
            write(&module.join(format!("bin/mod-{id}")), "");
        }
        write(&root.join("modules/broken/module.json"), "{");
        let renamed = document("other", "native-module", "bin/mod-other").to_string();
        write(&root.join("modules/renamed/module.json"), &renamed);

        let application = Application::new(root);
        let discovery = application.modules();
        let ids: Vec<&str> = discovery.modules.iter().map(ModuleSpec::id).collect();
        assert_eq!(ids, ["catalog", "scan"]);
        let skipped: Vec<&str> = discovery
            .skipped
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(
            skipped,
            [
                "absent",
                "broken",
                "escape",
                "fake-core",
                "renamed",
                "storaged"
            ]
        );

        let storaged = application.storaged(false).expect("storaged");
        let switch = (
            "ENABLE_BUILTIN_SCRAPER_PLUGINS".to_string(),
            "false".to_string(),
        );
        assert_eq!(storaged.env, [switch]);
        assert_eq!(storaged.manifest.version, "1.2.00");
        assert_eq!(storaged.policy, Policy::CoreService);
        let address = SocketAddr::from(([127, 0, 0, 1], 27580));
        let gateway = application.gateway(address).expect("gateway");
        let listen = ("MT_LISTEN".to_string(), "127.0.0.1:27580".to_string());
        assert!(gateway.env.contains(&listen));
        assert!(gateway.manifest.may_read_config("auth_password_hash"));
    }

    #[test]
    fn everything_the_host_starts_is_packaged() {
        let packaging = include_str!("../../../xtask/src/pack.rs");
        let list = packaging.split_once("CORE_BINARIES: [").expect("list").1;
        let list = list.split_once(';').expect("end").1;
        let list = list.split_once(';').expect("end").0;
        let entry = |manifest| ModuleManifest::from_json(manifest).expect("manifest").entry;
        let runner = Application::new("").plugin_runner();
        let runner = runner.to_string_lossy();
        for program in [&*entry(STORAGED), &*entry(GATEWAY), &*runner, "bin/mt-host"] {
            let name = program.strip_prefix("bin/").expect("in bin/");
            assert!(
                list.contains(&format!("\"{name}\"")),
                "{name} not in {list}"
            );
        }
    }

    #[test]
    fn an_empty_directory_reports_what_is_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let application = Application::new(dir.path());
        assert!(application.modules().modules.is_empty());
        let error = application.storaged(true).expect_err("no program");
        assert!(error.contains("bin/mt-storaged"), "{error}");
    }
}
