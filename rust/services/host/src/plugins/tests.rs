use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::identity::RootKey;
use crate::supervisor::HostPaths;

struct Fixture {
    dir: tempfile::TempDir,
    supervisor: Supervisor,
    registry: Arc<std::sync::Mutex<Registry>>,
    runtime: Arc<std::sync::Mutex<RuntimeDb>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = dir.path().join("app/bin/mt-plugin-runner");
        std::fs::create_dir_all(runner.parent().expect("parent")).expect("mkdir");
        std::fs::write(&runner, "#!/bin/sh\nexec sleep 300\n").expect("write");
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let run_root = dir.path().join("run");
        let paths = HostPaths::for_data_dir(dir.path()).with_run_root(&run_root);
        let runtime = RuntimeDb::open(dir.path()).expect("runtime.db");
        Self {
            supervisor: Supervisor::new(paths, RootKey::from_bytes([1; 32])),
            registry: Arc::new(std::sync::Mutex::new(Registry::new(run_root))),
            runtime: Arc::new(std::sync::Mutex::new(runtime)),
            dir,
        }
    }

    fn plugins(&self) -> Plugins {
        Plugins::new(
            Application::new(self.dir.path().join("app")),
            &self.dir.path().join("data"),
            true,
            self.supervisor.clone(),
            Arc::clone(&self.registry),
            Arc::clone(&self.runtime),
        )
    }

    fn builtin(&self, name: &str) {
        self.write(&format!("app/plugins/{name}"), name, &[]);
    }

    fn installed(&self, name: &str, version: &str) {
        self.write(&format!("data/plugins/{name}/{version}"), name, &[]);
    }

    fn write(&self, dir: &str, name: &str, config_keys: &[&str]) {
        let dir = self.dir.path().join(dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let document = json!({ "schema": 1, "id": name, "kind": "wasm-plugin", "version": "9.9.9",
                               "entry": "plugin.wasm", "config_keys": config_keys });
        std::fs::write(dir.join("plugin.json"), document.to_string()).expect("write");
        std::fs::write(dir.join("plugin.wasm"), "").expect("write");
    }

    async fn wasm_of(&self, name: &str) -> String {
        let spec = self.supervisor.spec(&module_id(name)).await.expect("spec");
        let wasm = spec.env.iter().find(|(key, _)| key == "MT_PLUGIN_WASM");
        wasm.expect("wasm").1.clone()
    }
}

#[tokio::test]
async fn built_in_plugins_run_until_switched_off_and_the_choice_is_remembered() {
    let fixture = Fixture::new();
    fixture.builtin("tmdb");
    fixture.builtin("bangumi");
    fixture.installed("extra", "1.0.0");
    let plugins = fixture.plugins();
    let (started, problems) = plugins.start_enabled().await;
    assert_eq!(started, ["plugin-bangumi", "plugin-tmdb"]);
    assert!(problems.is_empty(), "{problems:?}");
    let provider = |cap: &str| {
        let registry = lock(&fixture.registry);
        registry.provider_of(cap).map(str::to_string)
    };
    assert_eq!(provider("scraper.tmdb@1").as_deref(), Some("plugin-tmdb"));

    let off = plugins.disable("tmdb").await.expect("disable");
    assert!(!off.enabled && off.state.is_none());
    assert_eq!(provider("scraper.tmdb@1"), None);
    plugins.enable("extra", None).await.expect("enable");
    fixture.supervisor.shutdown().await;

    let next = Fixture {
        supervisor: Supervisor::new(
            fixture.supervisor.paths().clone(),
            RootKey::from_bytes([2; 32]),
        ),
        registry: Arc::new(std::sync::Mutex::new(Registry::new("/run/x"))),
        ..fixture
    };
    let (started, _) = next.plugins().start_enabled().await;
    assert_eq!(started, ["plugin-bangumi", "plugin-extra"]);
    next.supervisor.shutdown().await;
}

#[tokio::test]
async fn an_installed_plugin_follows_its_versions() {
    let fixture = Fixture::new();
    fixture.installed("extra", "1.0.9");
    fixture.installed("extra", "1.0.10");
    let plugins = fixture.plugins();
    let status = plugins.enable("extra", None).await.expect("enable");
    assert_eq!(status.versions, ["1.0.10", "1.0.9"]);
    assert_eq!(status.version, "1.0.10");
    let first = fixture.supervisor.process_pid("plugin-extra").await;
    plugins.enable("extra", None).await.expect("again");
    let same = fixture.supervisor.process_pid("plugin-extra").await;
    assert_eq!(first, same, "nothing changed, so nothing restarts");

    let status = plugins.enable("extra", Some("1.0.9")).await.expect("older");
    assert_eq!(status.version, "1.0.9");
    assert!(fixture.wasm_of("extra").await.contains("/1.0.9/"));
    let missing = plugins.enable("extra", Some("3.0.0")).await;
    assert!(matches!(missing, Err(PluginError::NotFound(_))));

    fixture.installed("extra", "1.1.0");
    let status = plugins.refresh("extra", None).await.expect("refresh");
    assert_eq!(status.expect("installed").version, "1.1.0");
    assert!(fixture.wasm_of("extra").await.contains("/1.1.0/"));

    std::fs::remove_dir_all(fixture.dir.path().join("data/plugins/extra")).expect("remove");
    assert_eq!(plugins.refresh("extra", None).await, Ok(None));
    assert_eq!(fixture.supervisor.status("plugin-extra").await, None);
    assert!(plugins.list().await.is_empty());
}

#[tokio::test]
async fn unusable_plugins_are_refused_with_a_reason() {
    let fixture = Fixture::new();
    fixture.write("data/plugins/nosy/1.0.0", "nosy", &["auth_password_hash"]);
    fixture.write("data/plugins/liar/1.0.0", "tmdb", &[]);
    fixture.installed("cache", "1.0.0");
    let plugins = fixture.plugins();
    let names: Vec<String> = plugins.list().await.into_iter().map(|p| p.name).collect();
    assert_eq!(names, ["liar", "nosy"]);
    for name in ["liar", "nosy"] {
        let refused = plugins.enable(name, None).await;
        assert!(matches!(refused, Err(PluginError::Invalid(_))), "{name}");
    }
    assert!(plugins.list().await.iter().all(|plugin| !plugin.enabled));
}
