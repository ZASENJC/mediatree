//! DIFF-110 over whole scans. A disk that is offline stays so for many of them.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Command;
use std::sync::atomic::Ordering;

use super::home::{copy, Home};
use super::run::{data_dir, scan, Memory};
use super::text;

/// `count` files in every folder, each file with its own size.
fn home(folders: &[(&str, usize)]) -> Home {
    let names: Vec<_> = folders
        .iter()
        .flat_map(|(folder, count)| (0..*count).map(move |i| format!("{folder}/{i}.mkv")))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    Home::with(&names)
}

/// Adds files that differ from those of [`home`].
fn add(home: &Home, folder: &str, count: usize) {
    for index in 0..count {
        let start = 1000 * folder.bytes().map(usize::from).sum::<usize>();
        home.write(&format!("{folder}/{index}.mkv"), 1 + index, start as u64);
    }
}

fn has_all(home: &Home, before: &BTreeMap<String, i64>) -> bool {
    let after = home.rows();
    before.iter().all(|(name, id)| after.get(name) == Some(id))
}

/// Scans several times and expects the `before` rows to stay each time.
async fn keeps_rows(home: &Home, before: &BTreeMap<String, i64>, notice: &str) {
    for pass in 1..=3 {
        let summary = home.scan().await;
        assert_eq!(summary.removed, 0, "scan {pass}: {summary:?}");
        let reason = summary.cleanup_skipped.unwrap_or_default();
        assert!(reason.contains(notice), "scan {pass}: {reason}");
        assert!(has_all(home, before), "scan {pass}");
    }
}

const UNMOUNTED: &str = "没有连上磁盘，或磁盘是空的";
const REPLACED: &str = "所在的磁盘和上次扫描时不同";
const EMPTY: &str = "是空的，可能是磁盘没有连上";
const LOSS: &str = "一下子少了一半以上的影片，可能是磁盘没有连上";

/// How a notice about a folder begins.
fn about(home: &Home, folder: &str, what: &str, rows: usize) -> String {
    let folder = home.media.join(folder);
    let folder = text(&folder).trim_end_matches('/');
    format!("“{folder}”{what}，{rows} 部影片找不到文件，记录先保留。")
}

#[tokio::test]
async fn diff_110_a_mount_that_is_gone_keeps_its_rows() {
    for state in [
        "empty",
        "still a mount, but empty",
        "missing",
        "an ordinary folder",
        "missing with its parent",
        "no list of mounts",
        "of the same disk",
    ] {
        let home = home(&[("Local", 30), ("disks/nas/Show", 3), ("disks/nas", 1)]);
        let id = if state == "of the same disk" { 1 } else { 7 };
        home.mount("disks/nas", id);
        if state == "no list of mounts" {
            home.hide_mounts();
        }
        home.scan().await;
        let before = home.rows();

        if state != "still a mount, but empty" {
            home.unmount("disks/nas");
        }
        let offline = if state == "missing with its parent" {
            "disks"
        } else {
            "disks/nas"
        };
        home.park(offline);
        match state {
            "empty" | "still a mount, but empty" => {
                fs::create_dir(home.media.join("disks/nas")).unwrap();
            }
            "an ordinary folder" | "of the same disk" => home.write("disks/nas/other.mkv", 1000, 0),
            _ => {}
        }
        let notice = about(&home, "disks/nas", UNMOUNTED, 4)
            + "连上磁盘后重新扫描即可；连续 30 天都找不到就会删除。如果确实不要了，可以现在就在网页上删除。";
        keeps_rows(&home, &before, &notice).await;

        // Everything else is cleaned up meanwhile.
        fs::remove_file(home.media.join("Local/0.mkv")).unwrap();
        let summary = home.scan().await;
        assert_eq!(summary.removed, 1, "{state}");
        assert_eq!(summary.cleanup_skipped.as_ref(), Some(&notice));

        home.unpark(offline);
        if state != "still a mount, but empty" {
            home.mount("disks/nas", id);
        }
        fs::remove_file(home.media.join("disks/nas/Show/0.mkv")).unwrap();
        // It may still be on a disk that has not come back.
        home.scan().await;
        assert!(home.rows().contains_key("disks/nas/Show/0.mkv"), "{state}");
        home.wait(30);
        home.scan().await;
        let mut expected = before;
        expected.remove("Local/0.mkv");
        expected.remove("disks/nas/Show/0.mkv");
        let mut after = home.rows();
        after.remove("disks/nas/other.mkv");
        assert_eq!(after, expected, "{state}");
    }
}

#[tokio::test]
async fn diff_110_another_disk_at_the_same_place_removes_nothing() {
    // The whole library, and a disk inside a larger one.
    for (mount, local) in [("", 0), ("nas", 50)] {
        let (show, other) = if mount.is_empty() {
            ("Show", "Other")
        } else {
            ("nas/Show", "nas/Other")
        };
        let home = home(&[("Local", local), (show, 4)]);
        home.mount(mount, 7);
        home.scan().await;
        let before = home.rows();

        home.park(show);
        home.mount(mount, 8);
        add(&home, other, 410);
        // The first scan dies after it has added rows.
        *home.store.fail_after.lock().unwrap() = Some(1 + home.store.batches());
        assert!(home.try_scan().await.is_err());
        *home.store.fail_after.lock().unwrap() = None;
        keeps_rows(&home, &before, &about(&home, mount, REPLACED, 4)).await;

        // The disks change places again, and now the rows of the other one stay.
        let before = home.rows();
        assert_eq!(before.len(), local + 414);
        home.park(other);
        home.unpark(show);
        home.mount(mount, 7);
        keeps_rows(&home, &before, &about(&home, mount, REPLACED, 410)).await;
    }
}

/// A disk was replaced and its files are being copied.
#[tokio::test]
async fn diff_110_a_copy_to_a_new_disk_in_progress_keeps_rows() {
    let home = home(&[("Show", 60), ("Rest", 40)]);
    home.mount("", 7);
    home.scan().await;
    let before = home.rows();
    home.mount("", 8);
    home.park("Rest");
    keeps_rows(&home, &before, &about(&home, "", REPLACED, 40)).await;
    home.unpark("Rest");
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (0, None));
    assert_eq!(home.rows(), before);
    // The new disk is what counts from now on.
    fs::remove_file(home.media.join("Rest/0.mkv")).unwrap();
    assert_eq!(home.scan().await.removed, 1);
}

/// NFS, SMB and FUSE do not say which file system they are.
#[tokio::test]
async fn diff_110_a_network_share_replaced_by_a_local_folder_keeps_rows() {
    for (before, after) in [(0, 8), (8, 0)] {
        let home = home(&[("Local", 60), ("nas", 40)]);
        home.mount("nas", before);
        home.scan().await;
        let rows = home.rows();
        home.park("nas");
        home.write("nas/leftover.mkv", 9000, 0);
        home.mount("nas", after);
        keeps_rows(&home, &rows, &about(&home, "nas", REPLACED, 40)).await;
    }
}

/// A new disk hides the folder it is mounted on.
#[tokio::test]
async fn diff_110_a_disk_mounted_over_files_keeps_their_rows() {
    let home = home(&[("Local", 60), ("Show", 10)]);
    home.scan().await;
    let before = home.rows();
    home.park("Show");
    home.write("Show/new.mkv", 9000, 0);
    home.mount("Show", 8);
    keeps_rows(&home, &before, &about(&home, "Show", REPLACED, 10)).await;
}

/// The scan has seen the files, but the disk is gone before the scan is over.
#[tokio::test]
async fn diff_110_a_disk_lost_during_a_scan_is_known_to_the_next_one() {
    for (disk, next, notice) in [
        ("nas", None, UNMOUNTED),
        ("nas", Some(8), REPLACED),
        ("", Some(8), REPLACED),
    ] {
        let home = Home::with(&["nas/1.mkv", "nas/2.mkv", "nas/3.mkv", "z/4.mkv"]);
        home.mount(disk, 7);
        home.swap_when_read("z", disk, &["other.mkv"], next);
        home.scan().await;
        let before = home.rows();
        assert!(before.len() >= 3, "{before:?}");
        let mut rows = before.clone();
        rows.retain(|name, _| disk.is_empty() || name.starts_with("nas/"));
        rows.remove("nas/other.mkv");
        keeps_rows(&home, &before, &about(&home, disk, notice, rows.len())).await;
    }
}

/// The other way round: at first the disk is not there yet.
#[tokio::test]
async fn diff_110_a_disk_mounted_during_a_scan_is_known_to_the_next_one() {
    let home = Home::with(&["nas/1.mkv", "z/2.mkv"]);
    home.scan().await;
    home.mount("nas", 7);
    home.unmount("nas");
    home.mount_when_read("nas", 7);
    home.write("z/3.mkv", 3, 0);
    home.scan().await;
    let before = home.rows();
    home.unmount("nas");
    home.park("nas");
    keeps_rows(&home, &before, &about(&home, "nas", UNMOUNTED, 1)).await;
}

/// Too much can change meanwhile, so the next scan decides.
#[tokio::test]
async fn diff_110_a_library_that_was_offline_when_the_scan_started_is_not_judged() {
    let home = home(&[("Show", 30)]);
    home.scan().await;
    let away = home.media.with_file_name("away");
    fs::rename(&home.media, &away).unwrap();
    fs::create_dir(&home.media).unwrap();
    fs::remove_file(away.join("Show/1.mkv")).unwrap();
    let media = home.media.clone();
    home.when_read("", move || {
        fs::remove_dir(&media).unwrap();
        fs::rename(away, media).unwrap();
    });
    let summary = home.scan().await;
    assert_eq!((summary.total, summary.removed), (29, 0));
    assert_eq!(home.scan().await.removed, 1);
}

#[tokio::test]
async fn diff_110_after_30_days_rows_are_removed_all_the_same() {
    let home = home(&[("Local", 30), ("disk2", 4), ("Old", 60), ("Link", 1)]);
    home.mount("disk2", 7);
    home.scan().await;
    home.mount("disk2", 8);
    for index in 0..2 {
        fs::remove_file(home.media.join(format!("disk2/{index}.mkv"))).unwrap();
    }
    home.park("Old");
    // The link is still there, so its movie is wanted.
    let link = home.media.join("Link/0.mkv");
    fs::remove_file(&link).unwrap();
    symlink("/nowhere/0.mkv", &link).unwrap();
    for _ in 0..3 {
        assert_eq!(home.scan().await.removed, 0);
    }
    home.wait(29);
    assert_eq!(home.scan().await.removed, 0);
    // A file that was back in between starts over.
    home.unpark("Old");
    home.park("Old/7.mkv");
    home.scan().await;
    home.unpark("Old/7.mkv");
    home.scan().await;
    home.park("Old");
    assert_eq!(home.scan().await.removed, 0);
    // The whole library was away for a while.
    let away = home.media.with_file_name("away");
    fs::rename(&home.media, &away).unwrap();
    home.scan().await;
    fs::rename(away, &home.media).unwrap();
    home.wait(1);
    let summary = home.scan().await;
    assert_eq!(summary.removed, 2, "{summary:?}");
    assert!(summary.cleanup_skipped.unwrap().contains(LOSS));
    home.wait(29);
    let summary = home.scan().await;
    assert_eq!(summary.removed, 60);
    let notice = summary.cleanup_skipped.unwrap();
    assert!(
        notice.contains("里的链接打不开，1 部影片找不到文件"),
        "{notice}"
    );
    assert_eq!(home.rows().len(), 33);
}

/// A clock that was wrong for a while must not use up the 30 days.
#[tokio::test]
async fn diff_110_a_date_in_the_future_counts_as_today() {
    let home = home(&[("Local", 10), ("Old", 30)]);
    home.scan().await;
    home.park("Old");
    home.scan().await;
    home.wait(-400);
    home.scan().await;
    home.wait(29);
    assert_eq!(home.scan().await.removed, 0);
    home.wait(1);
    assert_eq!(home.scan().await.removed, 30);
}

#[tokio::test]
async fn diff_110_an_emptied_folder_counts_as_offline_only_without_a_record() {
    let home = home(&[("Local", 30), ("Show", 18)]);
    home.scan().await;
    let before = home.rows();
    let empty = |name: &str| {
        fs::remove_dir_all(home.media.join(name)).unwrap();
        fs::create_dir(home.media.join(name)).unwrap();
    };
    empty("Show");
    for record in home.records() {
        fs::remove_file(record).unwrap();
    }
    keeps_rows(&home, &before, &about(&home, "Show", EMPTY, 18)).await;
    fs::remove_dir(home.media.join("Show")).unwrap();
    home.scan().await;
    home.wait(30);
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (18, None));

    // A folder that is known to be no mount was emptied by the user.
    add(&home, "Show", 18);
    home.scan().await;
    empty("Show");
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (18, None));
}

#[tokio::test]
async fn diff_110_only_the_folder_that_lost_its_files_waits() {
    let home = home(&[("Old/S1", 30), ("Old/S2", 30), ("Local", 40)]);
    home.scan().await;
    let mut before = home.rows();
    home.park("Old");
    fs::remove_file(home.media.join("Local/1.mkv")).unwrap();
    add(&home, "New", 500);
    let notice = about(&home, "Old", LOSS, 60);
    let summary = home.scan().await;
    assert_eq!(summary.removed, 1);
    assert!(summary.cleanup_skipped.unwrap().starts_with(&notice));
    before.remove("Local/1.mkv");
    // The new rows do not make the loss any smaller.
    keeps_rows(&home, &before, &notice).await;
    fs::remove_file(home.media.join("New/1.mkv")).unwrap();
    assert_eq!(home.scan().await.removed, 1);
    // Once it is over, the new rows count as well.
    home.unpark("Old");
    assert_eq!(home.scan().await.cleanup_skipped, None);
    assert!(has_all(&home, &before));
    fs::remove_dir_all(home.media.join("Old")).unwrap();
    assert_eq!(home.scan().await.removed, 60);
}

#[tokio::test]
async fn diff_110_new_files_do_not_hide_a_loss() {
    let home = home(&[("Old/S1", 60), ("Local", 40)]);
    home.scan().await;
    let before = home.rows();
    home.park("Old/S1");
    add(&home, "Old/S2", 410);
    // The first scan dies after it has added rows.
    *home.store.fail_after.lock().unwrap() = Some(1 + home.store.batches());
    assert!(home.try_scan().await.is_err());
    *home.store.fail_after.lock().unwrap() = None;
    assert_eq!(home.rows().len(), 260);
    keeps_rows(&home, &before, &about(&home, "Old", LOSS, 60)).await;
}

/// Files that were copied to another disk and then deleted have two rows for a while.
#[tokio::test]
async fn diff_110_merged_rows_do_not_hide_a_loss() {
    let home = home(&[("disk1", 30), ("Old", 32)]);
    home.scan().await;
    let mut expected = home.rows();
    expected.keys().for_each(|name| home.watch(name));
    for index in 0..30 {
        let (from, to) = (format!("disk1/{index}.mkv"), format!("disk2/{index}.mkv"));
        copy(&home, &from, &to);
        let id = expected.remove(&from).unwrap();
        expected.insert(to, id);
    }
    home.scan().await;
    home.park("disk1");
    home.park("Old");
    keeps_rows(&home, &expected, &about(&home, "Old", LOSS, 32)).await;
    assert_eq!(home.rows(), expected);
}

/// What an offline disk has lost must not keep deleted files of the other folders.
#[tokio::test]
async fn diff_110_an_offline_disk_does_not_count_as_a_loss_of_the_rest() {
    let home = home(&[("nas", 40), ("Local", 30)]);
    home.mount("nas", 7);
    home.scan().await;
    home.unmount("nas");
    home.park("nas");
    for index in 0..10 {
        fs::remove_file(home.media.join(format!("Local/{index}.mkv"))).unwrap();
    }
    assert_eq!(home.scan().await.removed, 10);
    assert_eq!(home.rows().len(), 60);
}

/// Without a list of mounts, a folder that is missing must not be taken for one.
#[tokio::test]
async fn diff_110_a_deleted_folder_is_no_mount_without_a_list_of_mounts() {
    let home = home(&[("Show", 5), ("Local", 30)]);
    home.hide_mounts();
    home.scan().await;
    home.park("Show");
    assert_eq!(home.scan().await.removed, 5);
}

#[tokio::test]
async fn diff_110_a_second_loss_is_measured_from_its_own_start() {
    let home = home(&[("A", 60), ("Local", 40)]);
    home.scan().await;
    home.park("A");
    add(&home, "B", 400);
    home.scan().await;
    let before = home.rows();
    assert_eq!(before.len(), 500);
    home.park("B");
    home.unpark("A");
    home.scan().await;
    add(&home, "C", 500);
    keeps_rows(&home, &before, &about(&home, "B", LOSS, 400)).await;
}

/// Two disks that go offline one after the other, while neither is back.
#[tokio::test]
async fn diff_110_two_losses_at_the_same_time_are_both_kept() {
    let home = home(&[("A", 60), ("B", 25), ("Local", 15)]);
    home.scan().await;
    let before = home.rows();
    home.park("A");
    home.scan().await;
    // The rest is measured without the first loss.
    for index in 0..10 {
        home.park(&format!("Local/{index}.mkv"));
    }
    assert_eq!(home.scan().await.removed, 10);
    for index in 0..10 {
        home.unpark(&format!("Local/{index}.mkv"));
    }
    home.scan().await;
    assert_eq!(home.rows(), before);
    home.park("B");
    for (folder, rows) in [("A", 60), ("B", 25)] {
        keeps_rows(&home, &before, &about(&home, folder, LOSS, rows)).await;
    }
}

#[tokio::test]
async fn diff_110_without_a_record_on_disk_nothing_is_removed() {
    let home = home(&[("Old", 60), ("Local", 40)]);
    home.scan().await;
    let before = home.rows();
    let dir = data_dir(&home.media).join("scan");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let probe = fs::write(dir.join("probe"), b"");
    assert!(probe.is_err(), "this test does not work as root");
    home.park("Old");
    add(&home, "New", 100);
    // First it is a loss, and then the new rows hide that.
    assert!(home.scan().await.cleanup_skipped.unwrap().contains(LOSS));
    let notice = "扫描的文件记录保存失败，60 部找不到文件的影片这次先保留。\
                  请检查数据目录的剩余空间和写入权限，然后重新扫描。";
    keeps_rows(&home, &before, notice).await;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    home.unpark("Old");
    assert_eq!(home.scan().await.cleanup_skipped, None);
    assert!(has_all(&home, &before));
}

#[tokio::test]
async fn diff_110_a_damaged_record_is_replaced_by_its_backup() {
    let home = home(&[("Local", 30), ("nas", 18)]);
    home.mount("nas", 7);
    home.scan().await;
    let before = home.rows();
    home.unmount("nas");
    home.park("nas");
    home.scan().await;
    let intact = fs::read_to_string(&home.records()[0]).unwrap();
    let foreign = intact.replacen("/media", "/other", 1);
    let old = intact.replacen("\"version\":3", "\"version\":2", 1);
    assert!(foreign != intact && old != intact);
    let deleted = home.media.join("Local/0.mkv");
    for damaged in [
        None,
        Some(""),
        Some("{\"version\":3"),
        Some(&foreign),
        Some(&old),
    ] {
        let [record, _] = home.records();
        match damaged {
            None => fs::remove_file(record).unwrap(),
            Some(content) => fs::write(record, content).unwrap(),
        }
        fs::remove_file(&deleted).unwrap();
        // This time nothing at all is removed, and the disk is still known.
        let summary = home.scan().await;
        assert_eq!(summary.removed, 0, "{damaged:?}");
        let notice = summary.cleanup_skipped.unwrap();
        assert!(
            notice.starts_with(&about(&home, "nas", UNMOUNTED, 18)),
            "{notice}"
        );
        let expected = "上次扫描的文件记录损坏了，无法确认 1 部找不到文件的影片是不是真的删除了";
        assert!(notice.contains(expected), "{notice}");
        assert!(has_all(&home, &before));
        let written = home
            .records()
            .map(|record| fs::read_to_string(record).unwrap());
        assert!(written[0] == written[1] && written[0].contains("\"version\":3"));

        assert_eq!(home.scan().await.removed, 1);
        home.write("Local/0.mkv", 1, 0);
        home.scan().await;
        assert!(has_all(&home, &before), "DIFF-121 brings it back");
    }
    // Without the backup as well, the next scan starts from nothing, and DIFF-121 has to help.
    for record in home.records() {
        fs::write(record, "{}").unwrap();
    }
    let summary = home.scan().await;
    assert!(summary.removed == 0 && summary.cleanup_skipped.unwrap().contains("损坏了"));
    assert_eq!(home.scan().await.removed, 18);
    home.unpark("nas");
    home.scan().await;
    assert_eq!(home.rows(), before);
}

#[tokio::test]
async fn diff_121_a_storage_pool_that_gets_its_disk_back_restores_the_rows() {
    let home = home(&[("Show", 100)]);
    home.mount("", 0);
    home.scan().await;
    let before = home.rows();
    // The folder stays, and nothing says that a disk is gone.
    let lost: Vec<_> = (0..40).map(|index| format!("Show/{index}.mkv")).collect();
    lost.iter().for_each(|name| home.park(name));
    assert_eq!(home.scan().await.removed, 40);
    assert_eq!(home.rows().len(), 60);
    lost.iter().for_each(|name| home.unpark(name));
    let summary = home.scan().await;
    assert_eq!((summary.total, summary.removed), (100, 0));
    assert_eq!(home.rows(), before);
}

#[tokio::test]
async fn diff_121_rows_stay_when_they_cannot_be_archived() {
    let home = home(&[("Show", 10)]);
    home.scan().await;
    let before = home.rows();
    home.park("Show/1.mkv");
    home.store.refuses_archive.store(true, Ordering::Relaxed);
    keeps_rows(&home, &before, "没有空间").await;
    home.store.refuses_archive.store(false, Ordering::Relaxed);
    assert_eq!(home.scan().await.removed, 1);
}

#[tokio::test]
async fn diff_110_links_without_a_target_keep_their_rows() {
    let home = home(&[("Local", 30)]);
    let disk = home.media.with_file_name("disk");
    fs::create_dir_all(disk.join("Films")).unwrap();
    fs::create_dir(home.media.join("linked")).unwrap();
    for index in 0..5 {
        let file = disk.join(format!("{index}.mkv"));
        fs::write(&file, vec![0; 100 + index]).unwrap();
        symlink(file, home.media.join(format!("linked/{index}.mkv"))).unwrap();
    }
    assert_eq!(home.scan().await.total, 35);
    // A row below a linked folder; the walk does not follow such links.
    let below = format!("{}/films/9.mkv", text(&home.media));
    fs::write(disk.join("Films/9.mkv"), b"").unwrap();
    symlink(disk.join("Films"), home.media.join("films")).unwrap();
    home.store.rows.lock().unwrap().insert(below, 99);
    let before = home.rows();

    let offline = disk.with_file_name("offline");
    fs::rename(&disk, &offline).unwrap();
    let notice = "/linked”里的链接打不开，5 部影片找不到文件，记录先保留。\
                  把链接指向的磁盘连上后重新扫描即可；如果确实不要了，请删除这些链接，再扫描一次。";
    keeps_rows(&home, &before, notice).await;

    fs::remove_file(home.media.join("linked/0.mkv")).unwrap();
    assert_eq!(home.scan().await.removed, 1);
    fs::rename(&offline, &disk).unwrap();
    assert_eq!(home.scan().await.cleanup_skipped, None);
    assert_eq!(home.rows().len(), 35);
}

/// Run by `tests/real_mounts.sh`.
#[tokio::test]
#[ignore = "mounts file systems, for which it needs a namespace of its own"]
async fn diff_110_real_mounts() {
    let temporary = tempfile::tempdir().unwrap();
    let media = temporary.path().join("media");
    let disk = media.join("disk");
    fs::create_dir_all(&disk).unwrap();
    let run = |program: &str, options: &[&str]| {
        let mut command = Command::new(program);
        assert!(command.args(options).arg(&disk).status().unwrap().success());
    };
    let mount = || run("mount", &["-t", "tmpfs", "none"]);
    let write = |name: &str, size: usize| fs::write(media.join(name), vec![0; size]).unwrap();
    let store = Memory::default();
    let scans = async |removed: i64, rows: usize, notice: Option<&str>| {
        for pass in 1..=3 {
            let summary = scan(&store, &media).await.unwrap();
            let expected = if pass == 1 { removed } else { 0 };
            assert_eq!(summary.removed, expected, "scan {pass}: {summary:?}");
            let reason = summary.cleanup_skipped;
            let folder = text(&disk);
            let notice = notice.map(|notice| format!("“{folder}”{notice}"));
            match (&reason, &notice) {
                (Some(reason), Some(notice)) => assert!(reason.starts_with(notice), "{reason}"),
                _ => assert_eq!(reason, notice),
            }
            assert_eq!(store.rows.lock().unwrap().len(), rows);
        }
    };
    mount();
    write("local.mkv", 1);
    for index in 1..=5 {
        write(&format!("disk/{index}.mkv"), 100 + index);
    }
    scans(0, 6, None).await;

    // Another file system on top of the first one, with a film and then without.
    mount();
    write("disk/other.mkv", 200);
    scans(0, 7, Some("所在的磁盘和上次扫描时不同，5 部")).await;
    fs::remove_file(disk.join("other.mkv")).unwrap();
    scans(0, 7, Some("没有连上磁盘，或磁盘是空的，6 部")).await;
    run("umount", &[]);
    scans(0, 7, Some("所在的磁盘和上次扫描时不同，1 部")).await;

    // What is deleted while the disk is there is gone; the rest stays when it is not.
    fs::remove_file(disk.join("1.mkv")).unwrap();
    scans(1, 6, Some("所在的磁盘和上次扫描时不同，1 部")).await;
    run("umount", &[]);
    scans(0, 6, Some("没有连上磁盘，或磁盘是空的，5 部")).await;
    fs::remove_dir(&disk).unwrap();
    scans(0, 6, Some("没有连上磁盘，或磁盘是空的，5 部")).await;
}
