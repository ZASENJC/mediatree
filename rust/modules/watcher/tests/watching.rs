//! `mod-watcher` as its own process, watching real folders.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use sdk::context::ModulePaths;
use sdk::testkit::{eventually, ModuleProcess, TestWorld};
use sdk::EventType;
use serde_json::{json, Value};

struct Rig {
    world: TestWorld,
    media: PathBuf,
}

impl Rig {
    async fn new(environment: &[(&str, &str)]) -> Self {
        let world = TestWorld::new("watcher").await;
        let (media, db) = (world.dir().join("media"), world.dir().join("browser.db"));
        fs::create_dir(&media).unwrap();
        mt_store::open_and_migrate(&db).unwrap();
        let paths = ModulePaths {
            media_root: Some(media.clone()),
            db_path: Some(db),
            ..ModulePaths::default()
        };
        let world = world.with_paths(paths);
        let world = environment
            .iter()
            .fold(world, |world, (name, value)| world.with_env(name, *value));
        Self { world, media }
    }

    async fn polling() -> Self {
        Self::new(&[
            ("FILE_WATCHER_FORCE_POLLING", "1"),
            ("FILE_WATCHER_POLL_DELAY_MS", "50"),
        ])
        .await
    }

    async fn spawn(&self) -> ModuleProcess {
        self.spawn_generation(1).await
    }

    async fn spawn_generation(&self, generation: u64) -> ModuleProcess {
        let program = env!("CARGO_BIN_EXE_mod-watcher");
        let mut module = self.world.spawn(program, generation);
        module.wait_ready().await;
        module
    }

    fn root(&self, library: &str) -> String {
        self.media.join(library).to_str().unwrap().to_owned()
    }

    fn library(&self, name: &str, enabled: bool) {
        fs::create_dir_all(self.media.join(name)).unwrap();
        let (db, _) = mt_store::open_and_migrate(&self.world.dir().join("browser.db")).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO library_settings (media_root, enabled) VALUES (?, ?)",
            (self.root(name), enabled),
        )
        .unwrap();
        let data = json!({ "media_root": self.root(name), "scraper": "auto", "enabled": enabled });
        let key = format!("library:{}", self.root(name));
        self.world
            .host()
            .emit(EventType::LibrarySettingsChanged, &key, data);
    }

    fn touch(&self, name: &str) {
        let path = self.media.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
    }

    /// The published events as (type, library, paths).
    fn events(&self) -> Vec<(&'static str, String, Value)> {
        let events = self.world.host().published().into_iter();
        events
            .map(|event| {
                let root = event.data["media_root"].as_str().unwrap().to_owned();
                assert_eq!(event.key, format!("library:{root}"));
                let library = root.rsplit('/').next().unwrap().to_owned();
                let paths = event.data.get("paths").cloned().unwrap_or_default();
                (event.kind.as_str(), library, paths)
            })
            .collect()
    }

    async fn event(&self, index: usize) -> (&'static str, String, Value) {
        eventually("an event is published", || self.events().len() > index).await;
        self.events()[index].clone()
    }
}

fn changed(library: &str, paths: Value) -> (&'static str, String, Value) {
    ("fs.changed", library.to_owned(), paths)
}

async fn watching(module: &ModuleProcess, root: &str) {
    let line = format!("Watching {root} ");
    eventually("the library is watched", || module.logs().contains(&line)).await;
}

/// Long enough for two looks and a report.
async fn a_while() {
    tokio::time::sleep(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_are_reported_together() {
    let rig = Rig::polling().await;
    rig.library("anime", true);
    rig.library("movies", false);
    rig.touch("anime/Show/01.mkv");
    let module = rig.spawn().await;
    watching(&module, &rig.root("anime")).await;
    rig.touch("movies/a.mkv");
    for episode in 2..5 {
        rig.touch(&format!("anime/Show/{episode:02}.mkv"));
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    let paths = json!(["Show/02.mkv", "Show/03.mkv", "Show/04.mkv"]);
    assert_eq!(rig.event(0).await, changed("anime", paths));
    a_while().await;
    assert_eq!(rig.events().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn notifications_find_changes_in_new_folders() {
    let rig = Rig::new(&[("FILE_WATCHER_FORCE_POLLING", "0")]).await;
    rig.library("anime", true);
    rig.touch("anime/Show/01.mkv");
    let module = rig.spawn().await;
    watching(&module, &rig.root("anime")).await;
    rig.touch("anime/New/01.mkv");
    assert_eq!(rig.event(0).await, changed("anime", json!(["New"])));
    rig.touch("anime/New/02.mkv");
    assert_eq!(rig.event(1).await, changed("anime", json!(["New/02.mkv"])));
    fs::remove_dir_all(rig.media.join("anime/Show")).unwrap();
    assert_eq!(rig.event(2).await, changed("anime", json!(["Show"])));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_mount_is_not_a_deletion() {
    let rig = Rig::polling().await;
    rig.library("anime", true);
    rig.touch("anime/Show/01.mkv");
    let module = rig.spawn().await;
    watching(&module, &rig.root("anime")).await;

    // First the empty mount point stays, then even that is gone.
    let (show, parked) = (rig.media.join("anime/Show"), rig.world.dir().join("parked"));
    fs::rename(&show, &parked).unwrap();
    a_while().await;
    fs::remove_dir(rig.media.join("anime")).unwrap();
    // The library list is read again meanwhile.
    rig.library("movies", false);
    a_while().await;
    assert_eq!(rig.events(), []);
    assert!(module.logs().contains("Waiting for it to come back"));

    rig.touch("anime/Show/01.mkv");
    rig.touch("anime/Show/02.mkv");
    let (kind, library, _) = rig.event(0).await;
    assert_eq!((kind, library.as_str()), ("fs.changed", "anime"));
    a_while().await;
    assert!(rig.events().len() <= 2, "{:?}", rig.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn libraries_come_and_go() {
    let rig = Rig::polling().await;
    fs::create_dir(rig.media.join("anime")).unwrap();
    let module = rig.spawn().await;
    // Before the setup wizard has run there is nothing to watch.
    a_while().await;
    assert_eq!(rig.events(), []);

    // The other folder has no settings yet, and only the scan module may write them.
    rig.library("movies", true);
    let registered = ("library.registered", "anime".to_owned(), Value::Null);
    watching(&module, &rig.root("movies")).await;
    eventually("both are reported", || rig.events().len() == 2).await;
    assert!(rig.events().contains(&registered), "{:?}", rig.events());

    rig.library("movies", false);
    let line = format!("No longer watching {}", rig.root("movies"));
    eventually("it is not watched", || module.logs().contains(&line)).await;
    rig.touch("movies/a.mkv");
    a_while().await;
    assert_eq!(rig.events().len(), 2);
    rig.library("movies", true);
    assert_eq!(rig.event(2).await, changed("movies", json!([])));
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_reports_what_was_found() {
    let rig = Rig::polling().await;
    rig.library("anime", true);
    rig.touch("anime/01.mkv");
    let mut module = rig.spawn().await;
    watching(&module, &rig.root("anime")).await;
    rig.touch("anime/02.mkv");
    // Found by now, but not reported, because more may follow.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(rig.events(), []);
    module.terminate().await;
    assert_eq!(rig.events(), [changed("anime", json!(["02.mkv"]))]);

    // Whatever happened in between, the next generation asks for a scan.
    let _module = rig.spawn_generation(2).await;
    assert_eq!(rig.event(1).await, changed("anime", json!([])));
}

// DIFF-005: Python dropped changes; here a list that is too long is only cut.
#[tokio::test(flavor = "multi_thread")]
async fn many_changes_become_one_event() {
    let rig = Rig::polling().await;
    rig.library("anime", true);
    rig.library("movies", true);
    let module = rig.spawn().await;
    watching(&module, &rig.root("anime")).await;
    watching(&module, &rig.root("movies")).await;
    for index in 0..150 {
        rig.touch(&format!("anime/{index:03}.mkv"));
    }
    rig.touch("movies/a.mkv");
    eventually("both are reported", || rig.events().len() == 2).await;
    for event in rig.world.host().published() {
        let is_long = event.key.ends_with("anime");
        let paths = event.data["paths"].as_array().unwrap().len();
        assert_eq!(paths, if is_long { 100 } else { 1 });
        assert_eq!(event.data["coalesced"], is_long);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_can_be_switched_off() {
    let rig = Rig::new(&[("FILE_WATCHER_ENABLED", "false")]).await;
    rig.library("anime", true);
    let module = rig.spawn().await;
    assert!(module.logs().contains("File watcher is disabled"));
}
