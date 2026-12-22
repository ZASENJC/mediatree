//! 媒体库的发现与校验，数据库是金标数据库的副本：`/media/library2` 已停用。

use std::path::Path;
use std::sync::Arc;

use sdk::context::ModulePaths;
use sdk::testkit::{eventually, TestWorld};
use sdk::{enabled_library, Database, Libraries, Module, ModuleManifest, ModuleRoutes, Routes};
use serde_json::json;

#[derive(Debug)]
struct Bare(ModuleManifest);

impl Module for Bare {
    fn manifest(&self) -> &ModuleManifest {
        &self.0
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.0, Arc::clone(&self)).finish()
    }
}

fn manifest() -> ModuleManifest {
    let demo = include_str!("support/demo.json");
    let mut manifest: serde_json::Value = serde_json::from_str(demo).unwrap();
    manifest["routes"] = json!([]);
    manifest["storage"]["read"] = json!({ "library_settings": ["*"] });
    manifest["config_keys"] = json!(["media_root"]);
    ModuleManifest::from_json(&manifest.to_string()).unwrap()
}

/// 一次校验的状态码与响应体；通过时是 200 和规范写法。
async fn check(world: &TestWorld, requested: &str) -> (u16, String) {
    let platform = world.platform();
    let database = Database::open(platform.context(), &manifest()).unwrap();
    match enabled_library(&platform, &database, requested).await {
        Ok(media_root) => (200, media_root),
        Err(failure) => (failure.status().as_u16(), failure.body()),
    }
}

async fn world(media_root: &Path) -> TestWorld {
    let world = TestWorld::new("demo").await;
    let golden = "../../../fixtures/golden/catalog_queries/catalog_queries.db";
    let copy = world.dir().join("browser.db");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(golden), &copy).unwrap();
    world.with_paths(ModulePaths {
        db_path: Some(copy),
        media_root: Some(media_root.to_owned()),
        ..ModulePaths::default()
    })
}

fn refused(status: u16, detail: &str) -> (u16, String) {
    (status, format!(r#"{{"detail":"{detail}"}}"#))
}

#[tokio::test]
async fn only_known_and_enabled_libraries_pass() {
    let media = tempfile::tempdir().unwrap();
    std::fs::create_dir(media.path().join("anime")).unwrap();
    let anime = media.path().join("anime").to_str().unwrap().to_owned();
    let on_disk = world(media.path()).await;
    assert_eq!(
        check(&on_disk, "").await,
        refused(400, "media_root required")
    );
    let spelled = format!(" {anime}/ ");
    assert_eq!(check(&on_disk, &spelled).await, (200, anime));
    let unknown = refused(404, "media_root not found");
    assert_eq!(check(&on_disk, "/media/library").await, unknown);
    assert_eq!(check(&on_disk, "  ").await, unknown);

    // 媒体根目录读不到时接受任何路径，停用仍然有效。
    let offline = world(Path::new("/nonexistent-media-root")).await;
    let kept = (200, "/media/library".to_owned());
    assert_eq!(check(&offline, "/media/library").await, kept);
    let disabled = refused(400, "media_root disabled");
    assert_eq!(check(&offline, "/media/library2").await, disabled);
}

#[tokio::test]
async fn new_folders_and_a_changed_media_root_show_up_at_once() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let world = world(first.path()).await;
    let mut platform = None;
    let _app = world
        .mount(|given| {
            platform = Some(given);
            Bare(manifest())
        })
        .await;
    let platform = platform.unwrap();
    assert!(Libraries::discover(&platform).await.roots().is_empty());

    std::fs::create_dir(first.path().join("anime")).unwrap();
    let found = Libraries::discover(&platform).await;
    assert_eq!(
        found.roots(),
        [first.path().join("anime").to_str().unwrap()]
    );

    // host 配置优先于环境变量。
    std::fs::create_dir(second.path().join("films")).unwrap();
    let wanted = second.path().to_str().unwrap();
    world.host().set_config("media_root", json!(wanted));
    eventually("the new media root is read", || {
        sdk::libraries::media_root(&platform) == wanted
    })
    .await;
    let found = Libraries::discover(&platform).await;
    assert_eq!(
        found.roots(),
        [second.path().join("films").to_str().unwrap()]
    );
}

/// macOS 的文件系统不接受这种目录名。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_name_that_is_not_utf8_is_not_a_library() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let media = tempfile::tempdir().unwrap();
    let broken = OsStr::from_bytes(b"films-\xff");
    for name in [OsStr::new("anime"), broken, OsStr::new("tv")] {
        std::fs::create_dir(media.path().join(name)).unwrap();
    }
    let world = world(media.path()).await;
    let platform = world.platform();
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt().with_writer(log.reopen().unwrap());
    let logging = tracing::subscriber::set_default(subscriber.finish());
    let expected = ["anime", "tv"].map(|name| media.path().join(name));
    let expected = expected.map(|path| path.to_str().unwrap().to_owned());
    for _ in 0..3 {
        let found = Libraries::discover(&platform).await;
        assert_eq!(found.roots(), expected);
    }
    drop(logging);
    // 每次请求都会列目录，同一个目录只记一次。
    let log = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(log.matches("目录名不是 UTF-8").count(), 1, "{log}");
}
