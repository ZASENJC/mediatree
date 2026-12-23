//! How long rows without a file wait, and when that time counts (DIFF-110).

use std::fs;
use std::os::unix::fs::symlink;

use super::home::Home;

const NOTHING_FOUND: &str =
    "media root is reachable but no media files were found while the database still has records";

/// `Local` with 10 files and `Old` with 30.
fn home() -> Home {
    let local = (0..10).map(|index| format!("Local/{index}.mkv"));
    let old = (0..30).map(|index| format!("Old/{index}.mkv"));
    let names: Vec<_> = local.chain(old).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    Home::with(&names)
}

fn set_clock(home: &Home, seconds: impl Into<Option<i64>>) {
    *home.clock.lock().unwrap() = seconds.into();
}

fn remove(home: &Home, name: &str) {
    fs::remove_file(home.media.join(name)).unwrap();
}

#[tokio::test]
async fn diff_110_what_comes_back_in_part_leaves_the_rest_waiting() {
    let home = home();
    home.scan().await;
    home.park("Old");
    home.scan().await;
    home.wait(10);
    home.unpark("Old");
    for index in 0..5 {
        remove(&home, &format!("Old/{index}.mkv"));
    }
    remove(&home, "Local/0.mkv");
    let summary = home.scan().await;
    assert_eq!(summary.removed, 1, "only the one that was there before");
    let notice = format!(
        "“{}”里之前一起找不到的影片还有 5 部没有回来，记录先保留；连续 30 天都找不到就会删除。\
         如果确实不要了，可以现在就在网页上删除。",
        home.media.display()
    );
    assert_eq!(summary.cleanup_skipped, Some(notice));
    home.wait(19);
    assert_eq!(home.scan().await.removed, 0);
    home.wait(1);
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (5, None));
}

/// A machine without a battery starts in 1970.
#[tokio::test]
async fn diff_110_before_the_clock_is_set_nothing_is_removed_and_no_time_counts() {
    let home = home();
    home.scan().await;
    home.park("Old");
    remove(&home, "Local/0.mkv");
    set_clock(&home, 1000);
    let summary = home.scan().await;
    assert_eq!(summary.removed, 0);
    let notice = summary.cleanup_skipped.unwrap();
    let expected = "这台机器的日期不对，1 部找不到文件的影片这次先保留。\
                    请把日期和时间调对，然后重新扫描。";
    assert!(notice.ends_with(expected), "{notice}");
    set_clock(&home, 1000 + 40 * 24 * 3600);
    assert_eq!(home.scan().await.removed, 0);

    set_clock(&home, None);
    assert_eq!(home.scan().await.removed, 1);
    home.wait(29);
    assert_eq!(home.scan().await.removed, 0);
    // What was noted with the right time is not forgotten.
    set_clock(&home, 1000);
    assert_eq!(home.scan().await.removed, 0);
    set_clock(&home, None);
    home.wait(1);
    assert_eq!(home.scan().await.removed, 30);
}

/// Making way for another file has nothing to do with the time.
#[tokio::test]
async fn diff_111_episodes_shift_while_the_clock_is_wrong() {
    let home = Home::with(&["E05.mkv", "E06.mkv", "E07.mkv", "E08.mkv"]);
    home.scan().await;
    home.watch("E05.mkv");
    home.watch("E07.mkv");
    let [five, seven] = ["E05.mkv", "E07.mkv"].map(|name| home.movie(name));
    set_clock(&home, 1000);
    home.park("E07.mkv");
    home.rename("E06.mkv", "E07.mkv");
    home.rename("E05.mkv", "E06.mkv");
    home.scan().await;
    home.park("E06.mkv");
    home.scan().await;
    set_clock(&home, None);
    home.scan().await;
    assert_eq!(home.movie("E07.mkv").progress, None);
    let parked = home.media.with_file_name("parked");
    for (from, to, movie) in [("E06.mkv", "E55.mkv", five), ("E07.mkv", "E77.mkv", seven)] {
        fs::rename(parked.join(from), home.media.join(to)).unwrap();
        home.scan().await;
        assert_eq!(home.movie(to), movie);
    }
}

#[tokio::test]
async fn diff_110_the_last_movies_go_after_30_days_if_the_disk_is_the_same() {
    for id in [7, 0] {
        let home = Home::with(&["Show/1.mkv", "Show/2.mkv", "3.mkv"]);
        home.mount("", id);
        home.scan().await;
        for name in home.rows().keys() {
            remove(&home, name);
        }
        let waits = async |days| {
            for _ in 0..2 {
                let summary = home.scan().await;
                assert_eq!(summary.removed, 0);
                assert_eq!(summary.cleanup_skipped.as_deref(), Some(NOTHING_FOUND));
            }
            home.wait(days);
        };
        waits(29).await;
        // Another disk, or none, says nothing about the files.
        home.mount("", 8);
        waits(100).await;
        home.unmount("");
        waits(100).await;
        home.mount("", id);
        let summary = home.scan().await;
        assert_eq!((summary.removed, summary.cleanup_skipped), (3, None));
        assert!(home.rows().is_empty());
    }
}

#[tokio::test]
async fn diff_110_without_any_file_links_and_other_disks_still_keep_their_rows() {
    let home = Home::with(&["a.mkv", "disk/b.mkv", "link/c.mkv", "new/d.mkv"]);
    home.mount("disk", 7);
    home.scan().await;
    home.unmount("disk");
    for name in home.rows().keys() {
        remove(&home, name);
    }
    fs::remove_dir(home.media.join("link")).unwrap();
    symlink("/nowhere", home.media.join("link")).unwrap();
    home.scan().await;
    home.wait(30);
    let summary = home.scan().await;
    assert_eq!(summary.removed, 2);
    assert_eq!(summary.cleanup_skipped.as_deref(), Some(NOTHING_FOUND));
    let rows = home.rows();
    let left: Vec<_> = rows.keys().map(String::as_str).collect();
    assert_eq!(left, ["disk/b.mkv", "link/c.mkv"]);
}
