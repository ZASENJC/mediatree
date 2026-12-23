//! DIFF-110 with disks that are really mounted. Run by `real_mounts.sh`, because it takes a
//! namespace of its own; without one these tests fail.

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use support::Rig;

fn run(program: &str, args: &[&str], path: &Path) {
    let status = Command::new(program).args(args).arg(path).status();
    assert!(status.unwrap().success(), "{program} {args:?}");
}

/// Loses a disk that `mount` puts at the path it gets, and gets it back.
async fn a_lost_disk_keeps_its_rows(local: usize, remote: usize, mount: impl Fn(&Path, &Path)) {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    let (disk, source) = (
        rig.media.join("anime/my disk"),
        rig.world.dir().join("source"),
    );
    for folder in [&disk, &source] {
        fs::create_dir(folder).unwrap();
    }
    mount(&source, &disk);
    for size in 1..=local {
        rig.write(&format!("anime/Local/{size}.mkv"), size);
    }
    for size in 1..=remote {
        rig.write(&format!("anime/my disk/Show/{size}.mkv"), 100 + size);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    for movie in rig.movies() {
        rig.watch(&movie, 60.0).await;
    }
    let before = rig.movies();
    assert_eq!(before.len(), local + remote);

    // The disk stays alive while it is out of reach.
    let handle = fs::File::open(&disk).unwrap();
    run("umount", &["--lazy"], &disk);
    let expected = format!("my disk”没有连上磁盘，或磁盘是空的，{remote} 部影片");
    for _ in 0..3 {
        let result = rig.scan(&module, &root).await;
        assert_eq!(result["removed"], 0, "{result}");
        let notice = result["cleanup_skipped"].as_str().unwrap();
        assert!(notice.contains(&expected), "{notice}");
        assert_eq!(rig.movies(), before);
    }
    drop(handle);
    // Another, empty disk is no better.
    run("mount", &["-t", "tmpfs", "tmpfs"], &disk);
    let result = rig.scan(&module, &root).await;
    assert_eq!(result["removed"], 0, "{result}");
    assert_ne!(result["cleanup_skipped"], Value::Null);
    assert_eq!(rig.movies(), before);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "mounts file systems, see real_mounts.sh"]
async fn diff_110_real_mounts_of_another_file_system() {
    let mount = |_: &Path, disk: &Path| run("mount", &["-t", "tmpfs", "tmpfs"], disk);
    a_lost_disk_keeps_its_rows(60, 40, mount).await;
    a_lost_disk_keeps_its_rows(1, 18, mount).await;
}

/// As when Docker mounts two folders of the same disk into a library.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "mounts file systems, see real_mounts.sh"]
async fn diff_110_real_mounts_of_a_folder_of_the_same_disk() {
    let mount =
        |source: &Path, disk: &Path| run("mount", &["--bind", source.to_str().unwrap()], disk);
    a_lost_disk_keeps_its_rows(60, 40, mount).await;
}
