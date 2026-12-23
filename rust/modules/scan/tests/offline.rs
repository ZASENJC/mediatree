//! DIFF-110 with the real programs: the cases an independent review found, which lost rows.

mod support;

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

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
            assert!(reason.contains(notice) && !reason.contains('{'), "{reason}");
            assert!(self.module.logs().contains(reason));
        }
    }

    fn write(&self, folder: &str, sizes: std::ops::Range<usize>) {
        for size in sizes {
            self.rig.write(&format!("anime/{folder}/{size}.mkv"), size);
        }
    }

    /// Until this is over, the module cannot write to one of its folders.
    async fn with_read_only(&self, folder: &str, during: impl AsyncFnOnce()) {
        let folder = self.rig.world.dir().join("data").join(folder);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = fs::write(folder.join("probe"), b"");
        assert!(probe.is_err(), "this test does not work as root");
        during().await;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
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
        .keeps(
            100,
            "anime”一下子少了一半以上的影片，可能是磁盘没有连上，100 部影片",
        )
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
            format!("“{mount}”没有连上磁盘，或磁盘是空的，18 部影片")
        } else {
            format!("“{mount}”是空的，可能是磁盘没有连上，18 部影片")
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
        .keeps(50, &format!("“{folder}”里的链接打不开，20 部影片"))
        .await;
    library.is_back("disk", 50).await;
}

/// A library with these folders, each with files of sizes that no other file has.
async fn library(folders: &[(&str, std::ops::Range<usize>)]) -> Watched {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for (folder, sizes) in folders {
        for size in sizes.clone() {
            rig.write(&format!("anime/{folder}/{size}.mkv"), size);
        }
    }
    Watched::new(rig, root).await
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_a_read_only_record_does_not_cost_progress() {
    let library = library(&[("Old", 1..61), ("Local", 101..141)]).await;
    let during = async || {
        library.park("anime/Old");
        library.write("New", 1001..1101);
        library.keeps(100, "先保留。").await;
    };
    library.with_read_only("scan", during).await;
    library.is_back("anime/Old", 100).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_a_damaged_record_does_not_cost_progress_while_a_disk_is_offline() {
    let library = library(&[("Local", 1..31), ("disk2", 101..119)]).await;
    let mount = library.rig.media.join("anime/disk2");
    library
        .rig
        .edit_record(|record| record["snapshot"]["mounts"] = json!([mount]));
    library.park("anime/disk2");
    library.keeps(48, "没有连上磁盘").await;
    for damage in [
        "{\"version\":2,\"libr",
        "",
        "{\"version\":0,\"library\":\"\",\"snapshot\":{}}",
    ] {
        fs::write(&library.rig.records()[0], damage).unwrap();
        library.keeps(48, "没有连上磁盘").await;
    }
    library.is_back("anime/disk2", 48).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_110_a_real_mass_deletion_can_be_confirmed_or_waited_for() {
    for is_confirmed in [true, false] {
        let library = library(&[("Old/S1", 1..31), ("Old/S2", 31..61), ("Local", 101..141)]).await;
        let rig = &library.rig;
        fs::remove_dir_all(rig.media.join("anime/Old")).unwrap();
        fs::remove_file(rig.media.join("anime/Local/101.mkv")).unwrap();
        // The other folder is cleaned up at once.
        assert_eq!(library.scan().await["removed"], 1);
        library
            .keeps(99, "anime/Old”一下子少了一半以上的影片")
            .await;
        if is_confirmed {
            // What `catalog.folder.delete` does, for which the rig has no lease.
            rig.edit("DELETE FROM movies WHERE folder_levels LIKE 'Old/%'");
        } else {
            rig.wait(30);
        }
        let result = library.scan().await;
        assert_eq!(result["removed"], if is_confirmed { 0 } else { 60 });
        assert_eq!(result["cleanup_skipped"], Value::Null);
        assert_eq!(rig.movies().len(), 39);
    }
}

/// Neither the mounts nor the file system tell that a part of a storage pool is gone.
#[tokio::test(flavor = "multi_thread")]
async fn diff_121_movies_of_a_lost_disk_come_back_with_everything() {
    let library = library(&[("Show", 1..101)]).await;
    let rig = &library.rig;
    rig.edit("INSERT INTO tags (movie_id, tag) SELECT id, 'mine' FROM movies");
    let before = rig.movies();
    let tags = rig.column("SELECT movie_id || tag FROM tags ORDER BY movie_id");
    let parked = rig.world.dir().join("parked");
    fs::create_dir(&parked).unwrap();
    let lost: Vec<_> = (1..101).filter(|size| size % 5 < 2).collect();
    for size in &lost {
        let name = format!("{size}.mkv");
        fs::rename(rig.media.join("anime/Show").join(&name), parked.join(name)).unwrap();
    }
    assert_eq!(library.scan().await["removed"], 40);
    assert_eq!(library.watched(), 60);
    library.scan().await;

    // Half of them are in another place now.
    fs::create_dir(rig.media.join("anime/New")).unwrap();
    let mut expected = before.clone();
    for (index, size) in lost.iter().enumerate() {
        let folder = if index % 2 == 0 { "Show" } else { "New" };
        let name = format!("{size}.mkv");
        let to = rig.path(&format!("anime/{folder}/{name}"));
        let suffix = format!("/{name}");
        let movie = expected
            .iter_mut()
            .find(|movie| movie.path.ends_with(&suffix));
        movie.unwrap().path.clone_from(&to);
        fs::rename(parked.join(name), to).unwrap();
    }
    expected.sort_by(|a, b| a.path.cmp(&b.path));
    let result = library.scan().await;
    assert_eq!(
        (&result["total"], &result["removed"]),
        (&100.into(), &0.into())
    );
    assert_eq!(rig.movies(), expected);
    assert_eq!(
        rig.column("SELECT movie_id || tag FROM tags ORDER BY movie_id"),
        tags
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_121_nothing_is_removed_while_the_archive_cannot_be_written() {
    let library = library(&[("Show", 1..11)]).await;
    fs::create_dir_all(library.rig.world.dir().join("data/removed")).unwrap();
    fs::remove_file(library.rig.media.join("anime/Show/1.mkv")).unwrap();
    let during = async || library.keeps(10, "没有写入权限").await;
    library.with_read_only("removed", during).await;
    assert_eq!(library.scan().await["removed"], 1);
    assert_eq!(library.watched(), 9);
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_121_an_archive_that_became_read_only_does_not_stop_scans() {
    let library = library(&[("Show", 1..11)]).await;
    let media = &library.rig.media;
    let (movie, parked) = (media.join("anime/Show/1.mkv"), media.join("parked"));
    fs::rename(&movie, &parked).unwrap();
    assert_eq!(library.scan().await["removed"], 1);
    fs::rename(&parked, &movie).unwrap();
    fs::remove_file(media.join("anime/Show/2.mkv")).unwrap();
    let folders = library.rig.world.dir().join("data/removed");
    let folder = fs::read_dir(folders).unwrap().next().unwrap().unwrap();
    let folder = format!("removed/{}", folder.file_name().to_str().unwrap());
    let during = async || {
        for size in 100..103 {
            // New files are added all the same.
            library.write("New", size..size + 1);
            let result = library.scan().await;
            assert_eq!(result["total"], size - 90, "{result}");
            assert_eq!((&result["removed"], library.watched()), (&0.into(), 10));
            let reason = result["cleanup_skipped"].as_str().unwrap();
            assert!(reason.contains("没有写入权限"), "{reason}");
        }
    };
    library.with_read_only(&folder, during).await;
    let result = library.scan().await;
    assert_eq!(
        (&result["removed"], &result["cleanup_skipped"]),
        (&1.into(), &Value::Null)
    );
    assert_eq!(library.watched(), 9);
}
