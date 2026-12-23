//! Files that are renamed while the library is listed (DIFF-111).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::home::{age, Home, Numbers};
use super::random::Random;

fn episode(number: usize) -> String {
    format!("Show/S01E{number:02}.mkv")
}

/// Every episode has been watched, and so have the films of another folder.
async fn home() -> Home {
    let names: Vec<_> = (1..=12).map(episode).collect();
    let names = names.iter().map(String::as_str);
    let names: Vec<_> = names
        .chain(["Films/Alien.mkv", "Films/Bambi.mkv"])
        .collect();
    let home = Home::with(&names);
    home.scan().await;
    for name in names {
        home.watch(name);
    }
    home
}

fn progress(home: &Home) -> BTreeMap<String, Option<u64>> {
    let names = home.rows().into_keys();
    names
        .map(|name| {
            let progress = home.movie(&name).progress;
            (name, progress)
        })
        .collect()
}

/// The names that files have, and those they get.
type Renames = Vec<(String, String)>;

fn rename(show: &Path, renames: &Renames) {
    let aside = |name: &str| show.join(format!("{name}.aside"));
    for (from, _) in renames {
        fs::rename(show.join(from), aside(from)).unwrap();
    }
    for (from, to) in renames {
        fs::rename(aside(from), show.join(to)).unwrap();
    }
}

fn shift(by: isize) -> Renames {
    let numbers = 1..=12;
    let shifted = numbers.map(|number: usize| (number, number.checked_add_signed(by).unwrap()));
    shifted
        .map(|(from, to)| (episode(from), episode(to)))
        .collect()
}

#[tokio::test]
async fn diff_111_files_renamed_while_they_are_listed_keep_their_progress() {
    let swap = vec![(episode(6), episode(9)), (episode(9), episode(6))];
    let elsewhere = vec![(episode(12), "Films/S01E12.mkv".to_owned())];
    let into_the_show = vec![("Films/Alien.mkv".to_owned(), episode(13))];
    let cases = [
        swap,
        shift(1),
        shift(-1),
        shift(20),
        elsewhere,
        into_the_show,
    ];
    for renames in cases {
        for looked_at in [1, 7, 12] {
            let home = home().await;
            let mut expected = progress(&home);
            let moved: Vec<_> = renames
                .iter()
                .map(|(from, _)| expected.remove(from))
                .collect();
            let targets = renames.iter().map(|(_, to)| to.clone());
            expected.extend(targets.zip(moved.into_iter().map(Option::unwrap)));

            let (media, changes) = (home.media.clone(), renames.clone());
            home.when_looked_at(&episode(looked_at), move || {
                rename(&media, &changes);
                false
            });
            let mut scans = 1;
            while home.scan().await.is_outdated {
                scans += 1;
            }
            assert_eq!(progress(&home), expected, "{looked_at}: {renames:?}");
            assert!(scans <= 2, "{looked_at}: {renames:?}");
        }
    }
}

/// Another part of the library is scanned as always.
#[tokio::test]
async fn diff_111_nothing_is_done_about_files_that_keep_changing_their_names() {
    let home = home().await;
    let before = progress(&home);
    let show = home.media.clone();
    let mut at = 6;
    home.when_looked_at(&episode(1), move || {
        let (from, to) = (at, 19 - at);
        at = to;
        rename(&show, &vec![(episode(from), episode(to))]);
        true
    });
    // Its file goes to the folder that keeps changing.
    home.rename("Films/Alien.mkv", &episode(20));
    home.rename("Films/Bambi.mkv", "Films/Bambi (1942).mkv");
    home.write("Films/New.mkv", 99, 0);

    let summary = home.scan().await;
    assert!(summary.is_outdated);
    assert_eq!((summary.removed, summary.cleanup_skipped), (0, None));
    let mut expected = before.clone();
    let bambi = expected.remove("Films/Bambi.mkv").unwrap();
    expected.insert("Films/Bambi (1942).mkv".to_owned(), bambi);
    expected.insert("Films/New.mkv".to_owned(), None);
    assert_eq!(progress(&home), expected);

    home.change_nothing();
    assert!(!home.scan().await.is_outdated);
    let alien = expected.remove("Films/Alien.mkv").unwrap();
    expected.insert(episode(20), alien);
    if home.media.join(episode(13)).exists() {
        let six = expected.remove(&episode(6)).unwrap();
        expected.insert(episode(13), six);
    }
    assert_eq!(progress(&home), expected);
}

/// Neither do such disks have every scan followed by another one.
#[tokio::test]
async fn diff_111_a_disk_without_real_file_numbers_is_not_restless() {
    for numbers in [Numbers::New, Numbers::Same] {
        let home = home().await;
        home.number_files(numbers);
        let before = progress(&home);
        for index in 0..3 {
            home.write("Films/growing.mkv", 100 + index, 0);
            assert!(!home.scan().await.is_outdated, "{numbers:?}");
        }
        let mut now = progress(&home);
        assert_eq!(now.remove("Films/growing.mkv"), Some(None));
        assert_eq!(now, before, "{numbers:?}");
    }
}

/// A file that is still being written, and covers that are saved next to it.
#[tokio::test]
async fn diff_111_a_folder_where_only_other_files_change_is_settled() {
    let home = home().await;
    let show = home.media.join("Show");
    let mut size = 0;
    home.when_looked_at(&episode(12), move || {
        size += 1;
        fs::write(show.join(format!("{size}.jpg")), "cover").unwrap();
        fs::write(show.join("S01E11.mkv"), vec![0; 1000 + size]).unwrap();
        true
    });
    let before = progress(&home);
    assert!(!home.scan().await.is_outdated);
    assert_eq!(progress(&home), before);
}

/// The time of a folder shows nothing about changes that follow each other quickly.
#[tokio::test]
async fn diff_111_a_folder_that_has_just_changed_is_listed_twice() {
    let home = home().await;
    let mut expected = progress(&home);
    let films = home.media.join("Films");
    let soon = SystemTime::now() + Duration::from_secs(3600);
    let set_time = move |folder: &Path| File::open(folder).unwrap().set_modified(soon).unwrap();
    set_time(&films);
    let media = home.media.clone();
    home.when_looked_at("Films/Bambi.mkv", move || {
        fs::rename(media.join(episode(6)), films.join("six.mkv")).unwrap();
        set_time(&films);
        false
    });
    assert!(!home.scan().await.is_outdated);
    let six = expected.remove(&episode(6)).unwrap();
    expected.insert("Films/six.mkv".to_owned(), six);
    assert_eq!(progress(&home), expected);
}

/// The folder of a download client.
#[tokio::test]
async fn diff_111_a_folder_that_keeps_getting_new_videos_is_settled() {
    let home = home().await;
    let mut expected = progress(&home);
    home.rename(&episode(6), &episode(20));
    let six = expected.remove(&episode(6)).unwrap();
    expected.insert(episode(20), six);
    let show = home.media.join("Show");
    let mut number = 100;
    home.when_looked_at(&episode(12), move || {
        number += 1;
        fs::write(show.join(format!("{number}.mkv")), vec![0; number]).unwrap();
        fs::create_dir(show.join(number.to_string())).unwrap();
        true
    });
    assert!(!home.scan().await.is_outdated);
    let mut now = progress(&home);
    now.retain(|_, progress| progress.is_some());
    assert_eq!(now, expected);
}

/// The file that is new in one folder has just left another one.
#[tokio::test]
async fn diff_111_a_new_video_from_another_folder_is_not_listed_twice() {
    let home = home().await;
    let mut expected = progress(&home);
    age(&home.media);
    let media = home.media.clone();
    home.when_looked_at(&episode(1), move || {
        fs::rename(media.join("Films/Alien.mkv"), media.join("Show/a.mkv")).unwrap();
        // The time does not show that a file has left.
        age(&media.join("Films"));
        false
    });
    assert!(!home.scan().await.is_outdated);
    let alien = expected.remove("Films/Alien.mkv").unwrap();
    expected.insert("Show/a.mkv".to_owned(), alien);
    assert_eq!(progress(&home), expected);
}

/// Two files that swap their names again and again, one rename at a time.
struct Swaps {
    show: PathBuf,
    renames_left: usize,
    random: Random,
}

impl Swaps {
    fn go_on(&mut self, renames: usize) {
        for _ in 0..renames.min(self.renames_left) {
            let (from, to) = match self.renames_left % 3 {
                0 => ("S01E06.mkv", "aside"),
                2 => ("S01E09.mkv", "S01E06.mkv"),
                _ => ("aside", "S01E09.mkv"),
            };
            fs::rename(self.show.join(from), self.show.join(to)).unwrap();
            self.renames_left -= 1;
        }
    }
}

/// Whether every movie still has its file afterwards. The scan sees any moment of the swaps;
/// which ones depends on the seed.
async fn is_right_after_swaps(seed: u64) -> bool {
    let home = home().await;
    let mut expected = home.rows();
    let mut random = Random(seed);
    let (often, swaps) = (1 + random.below(12), 1 + random.below(12));
    let swaps = Arc::new(Mutex::new(Swaps {
        show: home.media.join("Show"),
        renames_left: 3 * swaps,
        random,
    }));
    let at_a_look = Arc::clone(&swaps);
    home.when_looked_at("Show", move || {
        let mut swaps = at_a_look.lock().unwrap();
        if swaps.random.below(often) == 0 {
            let renames = 1 + swaps.random.below(3);
            swaps.go_on(renames);
        }
        swaps.renames_left > 0
    });
    while home.scan().await.is_outdated {}
    home.change_nothing();
    swaps.lock().unwrap().go_on(usize::MAX);
    while home.scan().await.is_outdated {}

    // The size is the number of the episode.
    if fs::metadata(home.media.join(episode(6))).unwrap().len() == 9 {
        let six = expected.insert(episode(6), expected[&episode(9)]);
        expected.insert(episode(9), six.unwrap());
    }
    home.rows() == expected
}

/// `SCAN_SEEDS=5000` tries more.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_files_that_swap_their_names_all_the_time_are_not_mixed_up() {
    let seeds = std::env::var("SCAN_SEEDS").map_or(200, |seeds| seeds.parse().unwrap());
    let seeds: Vec<u64> = (1..=seeds).collect();
    let mut wrong = Vec::new();
    for seeds in seeds.chunks(50) {
        let runs = seeds
            .iter()
            .map(|seed| (*seed, tokio::spawn(is_right_after_swaps(*seed))));
        for (seed, run) in runs.collect::<Vec<_>>() {
            if !run.await.unwrap() {
                wrong.push(seed);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
