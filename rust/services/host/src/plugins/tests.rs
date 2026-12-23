use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::identity::RootKey;
use crate::runtime_db::RuntimeDb;
use crate::supervisor::HostPaths;

struct Fixture {
    dir: tempfile::TempDir,
    supervisor: Supervisor,
    registry: Arc<std::sync::Mutex<Registry>>,
    events: EventLog,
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
            events: EventLog::new(Arc::new(std::sync::Mutex::new(runtime))),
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
            self.events.clone(),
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

    /// Lets every trial start run `script`, which finds the program's arguments in `$@`.
    fn checker(&self, script: &str) {
        let runner = self.dir.path().join("app/bin/mt-plugin-runner");
        let script = format!("[ \"$1\" = --self-check ] || exec sleep 300\n{script}");
        std::fs::write(&runner, format!("#!/bin/sh\n{script}\n")).expect("write");
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn staged(&self, dir: &str) -> PathBuf {
        self.dir.path().join("data/plugins/.staging").join(dir)
    }

    fn upload(&self, dir: &str, name: &str) {
        self.write(&format!("data/plugins/.staging/{dir}"), name, &[]);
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
    fixture.installed("empty", "1.0.0");
    std::fs::remove_file(
        fixture
            .dir
            .path()
            .join("data/plugins/empty/1.0.0/plugin.wasm"),
    )
    .expect("remove");
    fixture.write("data/plugins/liar/1.0.0", "tmdb", &[]);
    fixture.installed("cache", "1.0.0");
    let plugins = fixture.plugins();
    let names: Vec<String> = plugins.list().await.into_iter().map(|p| p.name).collect();
    assert_eq!(names, ["empty", "liar"]);
    for name in ["empty", "liar"] {
        let refused = plugins.enable(name, None).await;
        assert!(matches!(refused, Err(PluginError::Invalid(_))), "{name}");
    }
    assert!(plugins.list().await.iter().all(|plugin| !plugin.enabled));
}

#[tokio::test]
async fn an_upload_is_tried_out_before_it_is_installed() {
    let fixture = Fixture::new();
    let seen = fixture.dir.path().join("seen");
    fixture.checker(&format!(
        "(env; echo \"$@\"; ulimit -d) > {}",
        seen.display()
    ));
    fixture.installed("extra", "1.0.0");
    let plugins = fixture.plugins();
    plugins.enable("extra", None).await.expect("enable");

    fixture.upload("u1", "extra");
    let status = plugins.install("extra", "u1").await.expect("install");
    assert_eq!(status.version, "9.9.9");
    assert_eq!(status.versions, ["9.9.9", "1.0.0"]);
    assert!(!status.enabled && status.state.is_none(), "{status:?}");
    plugins.enable("extra", None).await.expect("enable");
    assert!(fixture.wasm_of("extra").await.contains("/9.9.9/"));
    assert!(!fixture.staged("u1").exists());
    let seen = std::fs::read_to_string(seen).expect("seen");
    assert!(seen.contains("--self-check --manifest "), "{seen}");
    assert!(seen.contains("MT_NET_OFFLINE=1"), "{seen}");
    assert!(seen.ends_with("\n1048576\n"), "the limit in KiB: {seen}");
    assert!(!seen.contains("HOME="), "the host's environment: {seen}");

    // The same version once more replaces the files.
    fixture.upload("u2", "extra");
    let installed = fixture.dir.path().join("data/plugins/extra/9.9.9");
    std::fs::write(fixture.staged("u2/new"), "").expect("write");
    plugins.install("extra", "u2").await.expect("again");
    assert!(installed.join("new").is_file());
    fixture.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_refused_upload_leaves_the_installation_as_it_was() {
    let fixture = Fixture::new();
    fixture.builtin("tmdb");
    fixture.installed("extra", "1.0.0");
    fixture.upload("before-the-start", "extra");
    let plugins = fixture.plugins();
    assert!(!fixture.staged("before-the-start").exists());

    fixture.upload("u", "extra");
    std::fs::remove_file(fixture.dir.path().join("app/bin/mt-plugin-runner")).expect("remove");
    let refused = plugins.install("extra", "u").await.expect_err("no runner");
    assert!(refused.text().contains("缺少运行插件的程序"), "{refused:?}");

    fixture.checker("echo \"plugin-runner: $5：组件与接口不符（load）\" >&2; exit 1");
    plugins.enable("extra", None).await.expect("enable");
    let running = fixture.supervisor.process_pid("plugin-extra").await;
    fixture.upload("u", "extra");
    let refused = plugins.install("extra", "u").await.expect_err("failed");
    let expected = "插件 extra 无效：plugin.wasm：组件与接口不符（load）";
    assert_eq!(refused, PluginError::Invalid(expected.to_string()));
    assert!(!fixture.staged("u").exists());

    fixture.checker("kill -9 $$");
    fixture.upload("u", "extra");
    let refused = plugins.install("extra", "u").await.expect_err("killed");
    assert!(refused.text().contains("异常退出"), "{refused:?}");

    fixture.checker("exit 0");
    fixture.upload("u", "tmdb");
    let refused = plugins.install("tmdb", "u").await.expect_err("built in");
    assert!(refused.text().contains("重名"), "{refused:?}");
    fixture.upload("u", "other");
    let refused = plugins.install("extra", "u").await.expect_err("other id");
    assert!(refused.text().contains("other"), "{refused:?}");
    fixture.upload("u", "extra");
    std::fs::remove_file(fixture.staged("u/plugin.wasm")).expect("remove");
    std::os::unix::fs::symlink("/bin/sh", fixture.staged("u/plugin.wasm")).expect("link");
    let refused = plugins.install("extra", "u").await.expect_err("outside");
    assert!(refused.text().contains("入口"), "{refused:?}");
    for staged in ["absent", "../extra", ""] {
        assert!(plugins.install("extra", staged).await.is_err(), "{staged}");
    }

    let status = plugins.list().await;
    let extra = status.iter().find(|plugin| plugin.name == "extra");
    assert_eq!(extra.expect("extra").versions, ["1.0.0"]);
    let same = fixture.supervisor.process_pid("plugin-extra").await;
    assert_eq!(running, same);
    fixture.supervisor.shutdown().await;
}

#[tokio::test]
async fn an_uploaded_plugin_gets_neither_credentials_nor_the_built_in_origin() {
    let fixture = Fixture::new();
    let keys = ["tmdb_access_token", "tmdb_api_key", "auth_user", "proxy"];
    fixture.write("data/plugins/extra/1.0.0", "extra", &keys);
    fixture.write("app/plugins/tmdb", "tmdb", &keys[..1]);
    let plugins = fixture.plugins();
    for (name, readable, origin) in [
        ("extra", "proxy", None),
        ("tmdb", "tmdb_access_token", Some("builtin")),
    ] {
        plugins.enable(name, None).await.expect("enable");
        let spec = fixture.supervisor.spec(&module_id(name)).await;
        let spec = spec.expect("spec");
        for key in keys {
            assert_eq!(spec.manifest.may_read_config(key), key == readable, "{key}");
        }
        assert!(spec.manifest.may_read_config(REQUEST_TIMEOUT));
        let found = spec.env.iter().find(|(key, _)| key == "MT_PLUGIN_ORIGIN");
        assert_eq!(found.map(|(_, value)| value.as_str()), origin);
    }
    fixture.supervisor.shutdown().await;
}

#[tokio::test]
async fn the_sites_of_uploaded_plugins_supply_images_while_they_are_in_use() {
    let fixture = Fixture::new();
    fixture.checker("exit 0");
    let state_hosts = |dir: &str, id: &str, hosts: &[&str]| {
        fixture.write(dir, id, &[]);
        let document = json!({ "id": id, "entry": "plugin.wasm", "version": "2.0.0",
                               "permissions": { "net": hosts } });
        let file = fixture.dir.path().join(dir).join("plugin.json");
        std::fs::write(file, document.to_string()).expect("write");
    };
    state_hosts("app/plugins/tmdb", "tmdb", &["api.example"]);
    state_hosts("data/plugins/one/1.0.0", "one", &["b.example", "a.example"]);
    state_hosts("data/plugins/two/1.0.0", "two", &["c.example", "a.example"]);
    let plugins = fixture.plugins();
    let (_, problems) = plugins.start_enabled().await;
    assert!(problems.is_empty(), "{problems:?}");

    let announced = || {
        let all = [(EventType::ConfigChanged, 0)];
        let events = lock(fixture.events.runtime()).events_after(&all, 100);
        events.expect("events").len()
    };
    let check = |plugins: &Plugins, hosts: &[&str], events: usize| {
        assert_eq!(Vec::from_iter(plugins.image_hosts()), hosts);
        assert_eq!(announced(), events);
    };
    check(&plugins, &[], 0);
    plugins.enable("one", None).await.expect("enable");
    check(&plugins, &["a.example", "b.example"], 1);
    plugins.enable("two", None).await.expect("enable");
    let all = ["a.example", "b.example", "c.example"];
    check(&plugins, &all, 2);
    plugins.enable("two", None).await.expect("again");
    check(&plugins, &all, 2);
    plugins.disable("one").await.expect("disable");
    check(&plugins, &["a.example", "c.example"], 3);

    // The choice outlives a restart.
    let next = fixture.plugins();
    next.start_enabled().await;
    check(&next, &["a.example", "c.example"], 4);

    // An update is switched off until the user agrees to what it asks for.
    let staged = "data/plugins/.staging/u";
    state_hosts(staged, "two", &["d.example"]);
    next.install("two", "u").await.expect("install");
    check(&next, &[], 5);
    next.enable("two", None).await.expect("enable");
    check(&next, &["d.example"], 6);
    std::fs::remove_dir_all(fixture.dir.path().join("data/plugins/two")).expect("remove");
    assert_eq!(next.refresh("two", None).await, Ok(None));
    check(&next, &[], 7);
    fixture.supervisor.shutdown().await;
}

#[test]
fn an_installation_that_was_interrupted_is_undone() {
    let fixture = Fixture::new();
    let demo = |version: &str| fixture.dir.path().join("data/plugins/demo").join(version);
    fixture.write("data/plugins/demo/.replaced", "demo", &[]);
    fixture.upload("abc", "demo");
    drop(fixture.plugins());
    assert!(demo("9.9.9").join("plugin.json").is_file());
    assert!(!demo(REPLACED).exists() && !fixture.staged("").exists());

    // The new one had already taken its place.
    fixture.write("data/plugins/demo/.replaced", "demo", &[]);
    std::fs::write(demo("9.9.9").join("new"), "").expect("write");
    drop(fixture.plugins());
    assert!(demo("9.9.9").join("new").is_file());
    assert!(!demo(REPLACED).exists());
}
