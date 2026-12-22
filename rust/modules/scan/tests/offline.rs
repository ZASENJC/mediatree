//! DIFF-110 with the real programs: the cases an independent review found, which lost rows.

mod support;

use std::fs;
use std::os::unix::fs::symlink;

use sdk::testkit::ModuleProcess;
use serde_json::{json, Value};
use support::Rig;

/// A library that was scanned once, with progress on every movie.
struct Watched {
    rig: Rig,
    root: String,
    module: ModuleProcess,
}

impl Watched {
    async fn new(rig: Rig, root: String) -> Self {
        let module = rig.spawn(1).await;
        let library = Self { rig, root, module };
        library.scan().await;
        for movie in library.rig.movies() {
            library.rig.watch(&movie, 60.0).await;
        }
        library
    }

    async fn scan(&self) -> Value {
        self.rig.scan(&self.module, &self.root).await
    }

    fn watched(&self) -> usize {
        let movies = self.rig.movies().into_iter();
        movies.filter(|movie| movie.position.is_some()).count()
    }

    /// Every scan has to keep the rows, not only the first one after the loss.
    async fn keeps(&self, count: usize, notice: &str) {
        for _ in 0..3 {
            let result = self.scan().await;
            assert_eq!(result["removed"], 0, "{result}");
            assert_eq!(self.watched(), count);
            let reason = result["cleanup_skipped"].as_str().unwrap_or_default();
            assert!(reason.contains(notice), "{reason}");
            assert!(self.module.logs().contains(reason));
        }
    }

    fn park(&self, name: &str) {
        let parked = self.rig.world.dir().join("parked");
        fs::rename(self.rig.media.join(name), parked).unwrap();
    }

    async fn is_back(&self, name: &str, count: usize) {
        let folder = self.rig.media.join(name);
        let _ = fs::remove_dir(&folder);
        fs::rename(self.rig.world.dir().join("parked"), folder).unwrap();
        let result = self.scan().await;
        assert_eq!(result["cleanup_skipped"], Value::Null);
        assert_eq!(self.watched(), count);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_a_folder_renamed_in_case_only_keeps_progress() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 1..=40 {
        rig.write(&format!("anime/Show/{index:02}.mkv"), index);
    }
    let library = Watched::new(rig, root).await;
    let media = &library.rig.media;
    fs::rename(media.join("anime/Show"), media.join("anime/show")).unwrap();
    let result = library.scan().await;
    assert_eq!(
        (&result["removed"], &result["cleanup_skipped"]),
        (&0.into(), &Value::Null)
    );
    assert_eq!((library.rig.movies().len(), library.watched()), (40, 40));
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_other_files_at_the_mount_point_remove_nothing() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 1..=100 {
        rig.write(&format!("anime/Old/{index:03}.mkv"), index);
    }
    let library = Watched::new(rig, root).await;
    library.park("anime/Old");
    for index in 1..=100 {
        library
            .rig
            .write(&format!("anime/Other/{index:03}.mkv"), 200 + index);
    }
    library
        .keeps(100, "100 of 100 files disappeared at once")
        .await;
    library.is_back("anime/Old", 100).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_a_lost_mount_keeps_its_rows() {
    // With what the last scan has recorded, and right after an upgrade without a record.
    for is_recorded in [true, false] {
        let rig = Rig::new().await;
        let root = rig.library("anime").await;
        for index in 1..=30 {
            rig.write(&format!("anime/disk1/{index:02}.mkv"), index);
        }
        for index in 1..=18 {
            rig.write(&format!("anime/disk2/Show/{index:02}.mkv"), 100 + index);
        }
        let library = Watched::new(rig, root).await;
        let mount = library.rig.media.join("anime/disk2");
        if is_recorded {
            // Real mounts are left to `src/tests/offline.rs`: they need another user
            // namespace, in which the module does not trust its socket.
            library.rig.edit_record(|record| {
                record["snapshot"]["mounts"] = json!([mount]);
            });
        } else {
            library.rig.remove_record();
        }
        library.park("anime/disk2/Show");
        let mount = mount.display();
        let notice = if is_recorded {
            format!("“{mount}”没有连上磁盘，或磁盘是空的，原有的 18 部影片")
        } else {
            format!("“{mount}”是空的，可能是磁盘没有连上，原有的 18 部影片")
        };
        library.keeps(48, &notice).await;
        library.is_back("anime/disk2/Show", 48).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_links_to_a_disk_that_is_offline_keep_their_rows() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 1..=30 {
        rig.write(&format!("anime/local/{index:02}.mkv"), index);
        rig.write(&format!("disk/{index:02}.mkv"), 100 + index);
    }
    fs::create_dir(rig.media.join("anime/linked")).unwrap();
    for index in 1..=20 {
        let file = format!("{index:02}.mkv");
        symlink(
            rig.media.join("disk").join(&file),
            rig.media.join("anime/linked").join(&file),
        )
        .unwrap();
    }
    let library = Watched::new(rig, root).await;
    assert_eq!(library.watched(), 50);
    library.park("disk");
    let folder = library.rig.path("anime/linked");
    library
        .keeps(50, &format!("“{folder}”里的链接打不开，原有的 20 部影片"))
        .await;
    library.is_back("disk", 50).await;
}
