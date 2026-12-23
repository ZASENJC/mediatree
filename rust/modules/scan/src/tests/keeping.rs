//! Which row stays when files are renamed, replaced, copied and deleted (DIFF-111, DIFF-121).

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::Ordering;

use super::home::{copy, Home};
use super::run::{Backup, Movie};
use super::text;

/// The files at the start, what happens to them, and the rows after another scan.
///
/// A file is followed by `p` when it has progress and by `t` when it has a title that was
/// scraped or edited. A row in the last column is `path=itp`: the file whose id it has, and
/// the last letters of those whose title and progress. `-` stands for none, and `*` for a
/// new id.
const CASES: &[(&str, &str, &str)] = &[
    // Renamed, moved to another disk, swapped and shifted.
    ("a:pt", "mv a b", "b=aaa"),
    ("a:pt b:", "cp a x/b; rm a", "b=b-- x/b=aaa"),
    ("a:pt b:pt", "mv a c; mv b a; mv c b", "a=bbb b=aaa"),
    ("a:p b:p", "mv b c; mv a b; new a", "a=*-- b=a-a c=b-b"),
    ("a:p b:p c:p", "rm a; mv b a; mv c b", "a=b-b b=c-c"),
    // Another version in the place of the old one, which is gone or was kept.
    ("a:pt", "new a", "a=aaa"),
    ("a:pt", "mv a b; new a", "a=*-- b=aaa"),
    ("a:pt", "new b; mv b a", "a=aaa"),
    // Another movie that got the name of one that is gone.
    ("a:pt b:pt", "mv b a", "a=bbb"),
    ("a:pt b:t", "mv b a", "a=bb-"),
    ("a:p b:", "mv b a", "a=b--"),
    ("a: b:", "mv b a", "a=b--"),
    (
        "a:p b:p",
        "out a; mv b a; scan; mv a b; in a a",
        "a=a-a b=b-b",
    ),
    ("a:p b:p", "out a; mv b a; scan; in a c", "a=b-b c=a-a"),
    ("a:pt b:p", "cp b a", "a=*-- b=b-b"),
    // A version of the same movie that a scan has seen under its own name.
    (
        "S1E6.x264:pt S1E6.x265:",
        "mv S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x26444",
    ),
    (
        "S1E6.x264:p S1E6.x265:t",
        "mv S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x264-4",
    ),
    (
        "S1E6.x264:pt S1E6.x265:pt",
        "mv S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x26555",
    ),
    (
        "S1E6.x264:t S1E6.x265:p",
        "mv S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x265-5",
    ),
    (
        "S1E6.x264: S1E6.x265:t",
        "mv S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x2655-",
    ),
    (
        "S1E6.x264: S1E6.x265:",
        "mv S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x264--",
    ),
    (
        "S1E6.x264:p S1E6.x265:",
        "cp S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x264-4 S1E6.x265=S1E6.x265--",
    ),
    // The scan has seen a copy before the original was deleted.
    ("a:pt", "cp a b; scan; rm a", "b=aaa"),
    ("a:t", "cp a b; scan; rm a", "b=aa-"),
    ("a:pt", "cp a b; scan; title b; rm a", "b=*ba"),
    ("a:pt", "cp a b; scan; watch b; rm a", "b=*-b"),
    ("a:pt", "cp a b; scan; title b; watch b; rm a", "b=*bb"),
    ("a:", "cp a b; scan; rm a", "b=*--"),
    ("a:pt", "cp a b; scan; rm b", "a=aaa"),
    ("a:t", "cp a b; scan; watch b; rm b", "a=aab"),
    ("a:pt", "ln a b; scan; title b; rm a", "b=*ba"),
    ("a:pt", "ln a b; ln a c; scan; title c; rm a; rm b", "c=*ca"),
    ("a:pt", "ln a b; ln a c; scan; rm a; rm b", "c=aaa"),
    ("a:p", "cp a b; scan; mv b a", "a=a-a"),
    ("a:pt", "cp a b; scan; watch b; mv b a", "a=*-b"),
    // A copy goes as well, and only one of the two has anything of the user's.
    ("a:p", "cp a b; scan; cp a c; rm a; rm b", "c=a-a"),
    ("b:p", "cp b a; scan; cp b c; rm a; rm b", "c=b-b"),
    ("a:p", "cp a b; scan; cp a c; rm a; scan; rm b", "c=a-a"),
    ("a:p", "cp a b; scan; cp a c; scan; rm a; rm b", "c=a-a"),
    // Another episode is no other version, not even when it was away for a while.
    ("S1E6:p S1E7:p", "mv S1E6 S1E7", "S1E7=S1E6-6"),
    (
        "S1E6:p S1E7:p",
        "out S1E6; scan; rm S1E7; in S1E6 S1E7",
        "S1E7=S1E6-6",
    ),
    (
        "S1E6: S1E7:p",
        "out S1E6; scan; rm S1E7; in S1E6 S1E7",
        "S1E7=S1E6--",
    ),
    ("S1E5:p", "mv S1E5 S1E6; new S1E5", "S1E5=*-- S1E6=S1E5-5"),
    (
        "S1E5:p b:",
        "out S1E5; scan; in S1E5 S1E6; new S1E5",
        "S1E5=*-- S1E6=S1E5-5 b=b--",
    ),
    // The content is that of the original, whatever the copy was called.
    (
        "S1E6:p",
        "cp S1E6 x/S1E7; scan; mv x/S1E7 S1E6",
        "S1E6=S1E6-6",
    ),
    // The content is known from another movie that is still there.
    (
        "S1E3:p S1E7:p",
        "rm S1E7; ln S1E3 S1E7",
        "S1E3=S1E3-3 S1E7=*--",
    ),
    (
        "S1E3:p S1E7:p",
        "rm S1E7; cp S1E3 S1E7",
        "S1E3=S1E3-3 S1E7=*--",
    ),
    // Two copies have swapped their names.
    (
        "a:p",
        "cp a b; scan; watch b; mv a c; mv b a; mv c b",
        "a=*-b b=a-a",
    ),
    // The original has another file in its place by then.
    ("a:pt", "cp a b; scan; new a", "a=aaa b=*--"),
    (
        "a:pt b:p",
        "cp a x/a; scan; mv b a; new b",
        "a=b-b b=*-- x/a=aaa",
    ),
    ("a:pt b:p", "cp a c; out b; scan; in b a", "a=b-b c=aaa"),
    (
        "a:pt b:p",
        "cp a c; out b; scan; watch c; in b a",
        "a=b-b c=*-c",
    ),
    // A copy starts without progress, even when a deleted one had some.
    ("a:pt", "cp a b", "a=aaa b=*--"),
    (
        "a:pt",
        "cp a b; scan; title b; rm a; scan; cp b c",
        "b=*ba c=*--",
    ),
    (
        "a:pt",
        "cp a b; scan; title b; rm a; scan; new b; new a",
        "a=aa- b=*ba",
    ),
    // Deleted and back, in its place, under another name and as another version.
    ("a:pt b:", "out a; scan; in a a", "a=aaa b=b--"),
    ("a:pt b:", "out a; scan; in a c", "b=b-- c=aaa"),
    (
        "a:pt b:",
        "out a; scan; in a d; cp d c; rm d",
        "b=b-- c=aaa",
    ),
    ("a:pt b:", "rm a; scan; new a", "a=aaa b=b--"),
    ("a:pt b:p", "rm a; scan; cp b a", "a=*-- b=b-b"),
    (
        "a:p b:p c:p d:",
        "out a; out b; out c; scan; in b a; in c b; in a c",
        "a=b-b b=c-c c=a-a d=d--",
    ),
    ("a:pt b:p", "mv b a; scan; new b", "a=b-b b=*--"),
    ("a:pt b:t", "out a; scan; in a b", "b=aaa"),
    ("a:pt b:p", "out a; scan; in a b", "b=aaa"),
    ("a: b:p", "out a; scan; in a b", "b=a--"),
    (
        "S1E6.x264:p S1E6.x265:p",
        "out S1E6.x265; scan; rm S1E6.x264; in S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x265-5",
    ),
    (
        "S1E6.x264:p S1E6.x265:t",
        "out S1E6.x265; scan; rm S1E6.x264; in S1E6.x265 S1E6.x264",
        "S1E6.x264=S1E6.x264-4",
    ),
    // It is back in its own place, as a copy, and another movie is gone from there.
    (
        "S1E6:p S1E7:p b:",
        "out S1E7; mv S1E6 S1E7; scan; rm S1E7; in S1E7 c; cp c S1E7; rm c",
        "S1E7=S1E7-7 b=b--",
    ),
    (
        "S1E6:p S1E7: b:",
        "out S1E7; mv S1E6 S1E7; scan; rm S1E7; in S1E7 c; cp c S1E7; rm c",
        "S1E7=S1E7-- b=b--",
    ),
    // There were several copies, and the one with progress counts.
    (
        "a:p b:",
        "cp a x/a; scan; rm x/a; scan; out a; scan; in a c; cp c d; rm c",
        "b=b-- d=a-a",
    ),
    (
        "a:p b:",
        "cp a x/c; scan; watch x/c; rm x/c; scan; out a; scan; in a c; cp c d; rm c",
        "b=b-- d=a-a",
    ),
    (
        "a:p b:",
        "ln a c; scan; rm a; rm c; scan; new a",
        "a=a-a b=b--",
    ),
    // Both links come back, and only one had progress. The other gets one row and keeps it.
    (
        "a:p b:",
        "ln a c; scan; out a; out c; scan; in a a; in c c",
        "a=a-a b=b-- c=*--",
    ),
    // The user has cleared the progress of the link that is left.
    (
        "a:p b:",
        "ln a c; scan; watch c; rm a; scan; mv c a; scan; clear a",
        "a=*-- b=b--",
    ),
    // The database is from before the scan that saw the new names.
    (
        "a:p b:p",
        "save; mv a c; mv b a; mv c b; scan; load",
        "a=b-b b=a-a",
    ),
    ("a:pt b:p", "save; out a; scan; load; in a c", "b=b-b c=aaa"),
    // Of what a movie had at a path only the last version is known, so the one before that
    // may take the place of another movie. Restoring a backup makes no difference.
    ("a:p b:p", "out a; new a; scan; rm b; in a b", "a=a-a b=b-b"),
    (
        "a:p b:p",
        "rm a; scan; save; new a; scan; out a; load; scan; new a; scan; rm b; in a b",
        "a=a-a b=b-b",
    ),
    // Here it is still known to be of another movie, which the backup does not have.
    (
        "a:p b:p",
        "rm a; scan; save; new a; scan; out a; load; scan; rm b; in a b",
        "b=*--",
    ),
    // It is from while a file was away, and the archive from after that.
    (
        "a:p b:",
        "out a; scan; save; in a a; scan; core",
        "a=a-a b=b--",
    ),
    (
        "a:p b:",
        "out a; scan; save; in a a; scan; core; scan; cp a c",
        "a=a-a b=b-- c=*--",
    ),
    (
        "a:p b:",
        "out a; scan; save; in a a; scan; watch a; mv a c; core; cp b a",
        "a=*-- b=b-- c=a-a",
    ),
    // A later database had the file as another movie.
    (
        "S1E7:p b:",
        "save; new S1E20; scan; watch S1E20; rm S1E7; mv S1E20 S1E7; scan; core",
        "S1E7=*-- b=b--",
    ),
    // It is from somewhere else, where the ids stand for other movies.
    ("a:p b:p", "exchange a b", "a=b-a b=a-b"),
    ("a:p b:p", "exchange a b; mv a c", "b=a-b c=*--"),
    // Rows that cannot be put into the archive stay, and so do those in their way.
    ("a:p b:", "refuse; rm a", "a=a-a b=b--"),
    ("a:p b:p", "refuse; mv b a", "a=a-a b=b-b"),
    (
        "a:p b:p c:p",
        "refuse; rm a; mv b a; mv c b",
        "a=a-a b=b-b c=c-c",
    ),
    (
        "a:p b:p",
        "refuse; rm a; mv b a; scan; allow; new b",
        "a=b-b b=*--",
    ),
    (
        "a:p b:",
        "out a; scan; refuse; in a a; scan; allow",
        "a=a-a b=b--",
    ),
];

struct Case {
    home: Home,
    /// The files that ids belong to.
    ids: HashMap<i64, String>,
    saved: Backup,
    files: u64,
}

impl Case {
    async fn new(files: &str) -> Self {
        let mut case = Self {
            home: Home::with(&[]),
            ids: HashMap::new(),
            saved: Backup::default(),
            files: 0,
        };
        let files: Vec<_> = files
            .split(' ')
            .map(|file| file.split_once(':').unwrap())
            .collect();
        for (name, _) in &files {
            case.write(name);
        }
        case.home.scan().await;
        let rows = case.home.rows();
        for (name, has) in files {
            case.ids
                .insert(rows[name_of(name).as_str()], name.to_owned());
            for (sign, step) in [('p', "watch"), ('t', "title")] {
                if has.contains(sign) {
                    case.step(&format!("{step} {name}")).await;
                }
            }
        }
        case
    }

    fn write(&mut self, name: &str) {
        self.files += 1;
        self.home.write_large(&name_of(name), self.files);
    }

    async fn step(&mut self, step: &str) {
        let words: Vec<_> = step.split(' ').collect();
        let names: Vec<_> = words[1..].iter().map(|name| name_of(name)).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let home = &self.home;
        match (words[0], names.as_slice()) {
            ("scan", _) => drop(home.scan().await),
            ("mv", [from, to]) => home.rename(from, to),
            ("cp", [from, to]) => copy(home, from, to),
            ("ln", [from, to]) => {
                fs::hard_link(home.media.join(from), home.media.join(to)).unwrap();
            }
            ("rm", [name]) => fs::remove_file(home.media.join(name)).unwrap(),
            ("new", _) => self.write(words[1]),
            ("out", [name]) => home.park(name),
            ("in", [from, to]) => {
                let parked = home.media.with_file_name("parked").join(from);
                fs::rename(parked, home.media.join(to)).unwrap();
            }
            ("watch", [name]) => {
                let letter = last_letter(words[1]);
                home.edit(name, |movie| movie.progress = Some(u64::from(letter)));
            }
            ("clear", [name]) => home.edit(name, |movie| movie.progress = None),
            ("title", [name]) => {
                let title = last_letter(words[1]).to_string();
                home.edit(name, |movie| movie.title = Some(title));
            }
            ("save", _) => self.saved = home.store.backup(&home.media),
            ("load", _) => home.store.restore(&home.media, self.saved.clone(), false),
            ("core", _) => home.store.restore(&home.media, self.saved.clone(), true),
            ("exchange", [one, other]) => exchange(home, one, other),
            ("refuse", _) => home.store.refuses_archive.store(true, Ordering::Relaxed),
            ("allow", _) => home.store.refuses_archive.store(false, Ordering::Relaxed),
            _ => panic!("{step}"),
        }
    }

    fn rows(&self) -> String {
        let rows = self.home.rows().into_iter().map(|(path, id)| {
            let Movie {
                progress, title, ..
            } = self.home.movie(&path);
            let id = self.ids.get(&id).map_or("*", String::as_str);
            let title = title.unwrap_or("-".to_owned());
            let progress = progress.map_or('-', |letter| char::from(letter as u8));
            format!("{}={id}{title}{progress}", path.trim_end_matches(".mkv"))
        });
        rows.collect::<Vec<_>>().join(" ")
    }
}

fn last_letter(name: &str) -> char {
    name.chars().last().unwrap()
}

fn name_of(name: &str) -> String {
    format!("{name}.mkv")
}

/// Swaps the ids of two rows, along with everything that hangs on them.
fn exchange(home: &Home, one: &str, other: &str) {
    let mut rows = home.store.rows.lock().unwrap();
    let mut movies = home.store.movies.lock().unwrap();
    let [one, other] = [one, other].map(|name| text(&home.media.join(name)).to_owned());
    let ids = (rows[&one], rows[&other]);
    rows.extend([(one, ids.1), (other, ids.0)]);
    let (first, second) = (movies.remove(&ids.0), movies.remove(&ids.1));
    movies.extend(first.map(|movie| (ids.1, movie)));
    movies.extend(second.map(|movie| (ids.0, movie)));
}

#[tokio::test]
async fn diff_111_progress_stays_with_its_file() {
    let mut wrong = Vec::new();
    for (files, steps, expected) in CASES {
        let mut case = Case::new(files).await;
        for step in steps.split("; ") {
            case.step(step).await;
        }
        // The second time nothing is left to be done.
        let mut ids = None;
        for scan in 1..=2 {
            case.home.scan().await;
            let rows = case.rows();
            let before = ids.replace(case.home.rows());
            if rows != *expected || before.is_some_and(|before| Some(before) != ids) {
                wrong.push(format!(
                    "{files} | {steps} | {expected}: {rows} after {scan}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
