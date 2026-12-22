//! DIFF-110 over whole scans. A disk that is offline stays so for many of them.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use super::home::Home;
use super::run::{scan, Memory};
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

/// Scans several times and expects the `missing` rows to stay each time.
async fn keeps_rows(home: &Home, before: &BTreeMap<String, i64>, notice: &str) {
    for pass in 1..=3 {
        let summary = home.scan().await;
        assert_eq!(summary.removed, 0, "scan {pass}: {summary:?}");
        let reason = summary.cleanup_skipped.unwrap_or_default();
        assert!(reason.contains(notice), "scan {pass}: {reason}");
        let after = home.rows();
        assert!(before.iter().all(|(name, id)| after.get(name) == Some(id)));
    }
}

fn park(home: &Home, name: &str) -> impl Fn() {
    let (folder, parked) = (home.media.join(name), home.media.with_file_name("parked"));
    fs::rename(&folder, &parked).unwrap();
    move || {
        let _ = fs::remove_dir_all(&folder);
        fs::rename(&parked, &folder).unwrap();
    }
}

#[tokio::test]
async fn diff_110_a_mount_that_is_gone_keeps_its_rows() {
    for state in [
        "empty",
        "missing",
        "an ordinary folder",
        "missing with its parent",
    ] {
        let home = home(&[("Local", 30), ("disks/nas/Show", 3), ("disks/nas", 1)]);
        home.mount("disks/nas", 7);
        home.scan().await;
        let before = home.rows();

        home.unmount("disks/nas");
        let offline = if state == "missing with its parent" {
            "disks"
        } else {
            "disks/nas"
        };
        let restore = park(&home, offline);
        match state {
            "empty" => fs::create_dir(home.media.join("disks/nas")).unwrap(),
            "an ordinary folder" => home.write("disks/nas/other.mkv", 1000, 0),
            _ => {}
        }
        let folder = text(&home.media).to_owned() + "/disks/nas";
        let notice = format!(
            "“{folder}”没有连上磁盘，或磁盘是空的，原有的 4 部影片找不到文件，记录没有删除。连上后重新扫描即可；\
             如果确实不要了，请在网页上删除这些影片。"
        );
        keeps_rows(&home, &before, &notice).await;

        // Everything else is cleaned up meanwhile.
        fs::remove_file(home.media.join("Local/0.mkv")).unwrap();
        let summary = home.scan().await;
        assert_eq!(summary.removed, 1, "{state}");
        assert_eq!(summary.cleanup_skipped.as_ref(), Some(&notice));

        restore();
        home.mount("disks/nas", 7);
        fs::remove_file(home.media.join("disks/nas/Show/0.mkv")).unwrap();
        home.scan().await;
        let summary = home.scan().await;
        // The mount hides what was written into its folder meanwhile.
        let is_hidden = state == "an ordinary folder";
        assert_eq!(summary.cleanup_skipped.is_some(), is_hidden, "{state}");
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
        let show = if mount.is_empty() { "Show" } else { "nas/Show" };
        let other = if mount.is_empty() {
            "Other"
        } else {
            "nas/Other"
        };
        let home = home(&[("Local", local), (show, 4)]);
        home.mount(mount, 7);
        home.scan().await;
        let before = home.rows();

        let restore = park(&home, show);
        home.mount(mount, 8);
        for index in 0..10 {
            home.write(&format!("{other}/{index}.mkv"), 500 + index, 0);
        }
        // The first scan dies after it has added rows, which must not make the loss look
        // small.
        *home.store.fail_after.lock().unwrap() = Some(1 + home.store.batches());
        for index in 0..400 {
            home.write(&format!("{other}/More/{index}.mkv"), 600 + index, 0);
        }
        assert!(home.try_scan().await.is_err());
        *home.store.fail_after.lock().unwrap() = None;
        keeps_rows(
            &home,
            &before,
            "换成了另一块磁盘，原有的 4 部影片找不到文件",
        )
        .await;

        // The disks change places again, and now the rows of the other one stay.
        let before = home.rows();
        assert_eq!(before.len(), local + 414);
        fs::remove_dir_all(home.media.join(other)).unwrap();
        restore();
        home.mount(mount, 7);
        keeps_rows(
            &home,
            &before,
            "换成了另一块磁盘，原有的 410 部影片找不到文件",
        )
        .await;
    }
}

#[tokio::test]
async fn diff_110_files_copied_to_a_new_disk_are_cleaned_up_as_usual() {
    let home = home(&[("Local", 5), ("nas", 5)]);
    home.mount("nas", 7);
    home.scan().await;
    home.mount("nas", 8);
    fs::remove_file(home.media.join("nas/0.mkv")).unwrap();
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (1, None));
    // The new disk is what counts from now on.
    for index in 1..5 {
        fs::remove_file(home.media.join(format!("nas/{index}.mkv"))).unwrap();
    }
    home.write("nas/new.mkv", 100, 0);
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (4, None));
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
    fs::remove_file(home.record()).unwrap();
    let notice = "是空的，可能是磁盘没有连上，原有的 18 部影片找不到文件，记录没有删除。\
                  连上后重新扫描即可；如果确实不要了，请删除这个空文件夹，再扫描一次。";
    keeps_rows(&home, &before, notice).await;
    fs::remove_dir(home.media.join("Show")).unwrap();
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (18, None));

    // A folder that is known to be no mount was emptied by the user.
    for index in 0..18 {
        home.write(&format!("Show/{index}.mkv"), 100 + index, 0);
    }
    home.scan().await;
    empty("Show");
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (18, None));
}

#[tokio::test]
async fn diff_110_half_of_a_library_stays_missing_scan_after_scan() {
    let home = home(&[("Old", 60), ("Local", 40)]);
    home.scan().await;
    let before = home.rows();
    let restore = park(&home, "Old");
    for index in 0..500 {
        home.write(&format!("New/{index}.mkv"), 1000 + index, 0);
    }
    let notice = "60 of 100 files disappeared at once (over 50%)";
    keeps_rows(&home, &before, notice).await;
    // Once it is over, the new rows count as well.
    restore();
    assert_eq!(home.scan().await.cleanup_skipped, None);
    fs::remove_dir_all(home.media.join("Old")).unwrap();
    assert_eq!(home.scan().await.removed, 60);
}

#[tokio::test]
async fn diff_110_a_renamed_folder_whose_files_look_alike_keeps_the_old_rows() {
    let home = Home::with(&[]);
    for index in 0..40 {
        home.write(&format!("Show/{index}.mkv"), 1, 0);
    }
    home.scan().await;
    let before = home.rows();
    home.rename("Show", "show");
    keeps_rows(&home, &before, "40 of 40 files disappeared at once").await;
    assert_eq!(home.rows().len(), 80);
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
    let notice = "/linked”里的链接打不开，原有的 5 部影片找不到文件，记录没有删除。\
                  把链接指向的磁盘连上后重新扫描即可；如果确实不要了，请删除这些链接，再扫描一次。";
    keeps_rows(&home, &before, notice).await;

    fs::remove_file(home.media.join("linked/0.mkv")).unwrap();
    assert_eq!(home.scan().await.removed, 1);
    fs::rename(&offline, &disk).unwrap();
    assert_eq!(home.scan().await.cleanup_skipped, None);
    assert_eq!(home.rows().len(), 35);
}

/// `unshare -rm cargo test -p scan --lib real_mounts -- --ignored`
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
    scans(0, 7, Some("换成了另一块磁盘，原有的 5 部")).await;
    fs::remove_file(disk.join("other.mkv")).unwrap();
    scans(0, 7, Some("没有连上磁盘，或磁盘是空的，原有的 6 部")).await;
    run("umount", &[]);
    scans(0, 7, Some("换成了另一块磁盘，原有的 1 部")).await;

    // What is deleted while the disk is there is gone; the rest stays when it is not.
    fs::remove_file(disk.join("1.mkv")).unwrap();
    scans(1, 6, Some("换成了另一块磁盘，原有的 1 部")).await;
    run("umount", &[]);
    scans(0, 6, Some("没有连上磁盘，或磁盘是空的，原有的 5 部")).await;
    fs::remove_dir(&disk).unwrap();
    scans(0, 6, Some("没有连上磁盘，或磁盘是空的，原有的 5 部")).await;
}
