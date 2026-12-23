//! Which picture is the cover of a movie after scans, new names and scraping (DIFF-134).

mod support;

use std::collections::BTreeMap;
use std::fs;

use sdk::testkit::ModuleProcess;
use serde_json::json;
use support::{Movie, Rig};

const UPLOADED: &str = "00000000000000aa";
const CHOSEN: &str = "user-00000000000000bb";
const SCRAPED: &str = "00000000000000cc";
/// The address of the scraped cover, or of the chosen one.
const ADDRESS: &str = "https://image.example/";

struct Library {
    rig: Rig,
    root: String,
    module: ModuleProcess,
}

impl Library {
    async fn new(files: &[&str]) -> Self {
        let rig = Rig::new().await;
        let root = rig.library("Films").await;
        for (number, name) in files.iter().enumerate() {
            rig.write(&format!("Films/{name}"), number + 1);
        }
        let module = rig.spawn(1).await;
        let library = Self { rig, root, module };
        library.scan().await;
        library
    }

    async fn scan(&self) {
        self.rig.scan(&self.module, &self.root).await;
    }

    fn movie(&self, name: &str) -> Movie {
        let path = format!("{}/{name}", self.root);
        let mut movies = self.rig.movies().into_iter();
        movies.find(|movie| movie.path == path).unwrap()
    }

    async fn choose(&self, name: &str, cover: &str, address: Option<&str>) {
        let id = self.movie(name).id;
        let args = json!({ "movie_id": id, "cover_local": cover, "cover_remote": address });
        let command = "artwork.set_movie_cover";
        self.rig.command("artwork", command, args).await;
    }

    /// As metadata and artwork do; only rescraping replaces what is there.
    async fn scrape(&self, replace: bool) {
        for Movie { id, .. } in self.rig.movies() {
            let address = format!("{ADDRESS}{id}");
            let fields = json!({
                "title": "Scraped", "cover_remote": address, "tmdb_id": 1, "tmdb_type": "movie",
                "scraper_source": "tmdb",
            });
            let args = json!({
                "movie_id": id, "media_root": self.root, "fields": fields, "replace": replace,
            });
            let command = "metadata.apply_movie";
            self.rig.command("metadata", command, args).await;
            let args = json!({
                "media_root": self.root, "movie_ids": [id], "cover_remote": address,
                "cover_local": SCRAPED,
            });
            let command = "artwork.set_cover_local";
            self.rig.command("artwork", command, args).await;
        }
    }

    /// By the path of the movie below the library.
    fn covers(&self) -> BTreeMap<String, String> {
        let sql = "SELECT path || '|' || COALESCE(cover_local, '-') FROM movies";
        let covers = self.rig.column(sql).into_iter().map(|line| {
            let (path, cover) = line.split_once('|').unwrap();
            let below = |path: &str| path.replace(&format!("{}/", self.root), "");
            (below(path), below(cover))
        });
        covers.collect()
    }

    fn check(&self, expected: &[(&str, &str)], when: &str) {
        let expected = expected
            .iter()
            .map(|(path, cover)| ((*path).to_owned(), (*cover).to_owned()));
        assert_eq!(self.covers(), expected.collect(), "{when}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_134_a_cover_that_the_user_has_chosen_stays() {
    let library = Library::new(&[
        "A (2001)/A (2001).mkv",
        "B (2002)/B (2002).mkv",
        "Show/Show S01E01.mkv",
        "Show/Show S01E02.mkv",
        "Show/Show S01E03.mkv",
        "A (2001)/poster.jpg",
        "B (2002)/poster.jpg",
        "Show/Show S01E01.still.jpg",
    ])
    .await;
    let address = Some("https://image.example/mine");
    for (name, cover, address) in [
        ("A (2001)/A (2001).mkv", UPLOADED, None),
        ("B (2002)/B (2002).mkv", CHOSEN, address),
        ("Show/Show S01E01.mkv", UPLOADED, None),
        ("Show/Show S01E02.mkv", CHOSEN, address),
    ] {
        library.choose(name, cover, address).await;
    }
    let mut expected = [
        ("A (2001)/A (2001).mkv", UPLOADED),
        ("B (2002)/B (2002).mkv", CHOSEN),
        ("Show/Show S01E01.mkv", UPLOADED),
        ("Show/Show S01E02.mkv", CHOSEN),
        ("Show/Show S01E03.mkv", "-"),
    ];
    library.scan().await;
    library.check(&expected, "after a scan");
    library.scrape(false).await;
    expected[4].1 = SCRAPED;
    library.check(&expected, "after scraping");
    library.scan().await;
    library.check(&expected, "after another scan");

    // To folders with a cover of their own, and to names of other films.
    let films = library.rig.media.join("Films");
    for (from, to) in [
        ("A (2001)/A (2001).mkv", "B (2002)/C (2003).mkv"),
        ("B (2002)/B (2002).mkv", "A (2001)/D (2004).mkv"),
        ("Show", "Other"),
    ] {
        fs::rename(films.join(from), films.join(to)).unwrap();
    }
    library.scan().await;
    let mut expected = [
        ("A (2001)/D (2004).mkv", CHOSEN),
        ("B (2002)/C (2003).mkv", UPLOADED),
        ("Other/Show S01E01.mkv", UPLOADED),
        ("Other/Show S01E02.mkv", CHOSEN),
        ("Other/Show S01E03.mkv", "-"),
    ];
    library.check(&expected, "after new names");
    library.scrape(false).await;
    library.scan().await;
    expected[4].1 = SCRAPED;
    library.check(&expected, "after scraping for the new names");

    // They are gone for one scan.
    let away = library.rig.media.join("away");
    fs::rename(films.join("Other"), &away).unwrap();
    library.scan().await;
    assert_eq!(library.covers().len(), 2);
    fs::rename(&away, films.join("Other")).unwrap();
    library.scan().await;
    library.check(&expected, "after a return");

    library.scrape(true).await;
    for (_, cover) in &mut expected {
        *cover = SCRAPED;
    }
    library.check(&expected, "after rescraping");
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_134_a_scraped_cover_only_gives_way_to_a_cover() {
    let library = Library::new(&[
        "A (2001)/A (2001).mkv",
        "Show/Season 1/Show S01E01.mkv",
        "Show/Season 1/Show S01E02.mkv",
        "A (2001)/scene.jpg",
        "Show/Season 1/Show S01E01.still.jpg",
    ])
    .await;
    let (film, one, two) = (
        "A (2001)/A (2001).mkv",
        "Show/Season 1/Show S01E01.mkv",
        "Show/Season 1/Show S01E02.mkv",
    );
    let still = "Show/Season 1/Show S01E01.still.jpg";
    let first = [(film, "A (2001)/scene.jpg"), (one, still), (two, "-")];
    library.check(&first, "before scraping");
    library.scrape(false).await;
    let scraped = [film, one, two].map(|name| (name, SCRAPED));
    library.check(&scraped, "after scraping");
    library.scan().await;
    library.check(&scraped, "after a scan");

    // What earlier versions have made of it. The address is still there.
    library.rig.edit(&format!(
        "UPDATE movies SET cover_local='{root}/{still}' WHERE path LIKE '%/Show S01E0%';
         UPDATE movies SET cover_local='{root}/A (2001)/scene.jpg' WHERE path LIKE '%/A (2001).mkv'",
        root = library.root
    ));
    library.scan().await;
    library.check(
        &[film, one, two].map(|name| (name, "-")),
        "after the update",
    );

    library.scrape(false).await;
    library
        .rig
        .touch("Films/Show/Season 1/Show S01E01-thumb.jpg");
    library.scan().await;
    library.check(&scraped, "with a picture named after an episode");

    library.rig.touch("Films/Show/poster.jpg");
    library.rig.touch("Films/A (2001)/A (2001).jpg");
    library.scan().await;
    let named = [
        (film, "A (2001)/A (2001).jpg"),
        (one, "Show/poster.jpg"),
        (two, "Show/poster.jpg"),
    ];
    library.check(&named, "with covers in the folders");
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_134_a_picture_of_an_episode_counted_in_words_is_no_cover() {
    let (one, two) = (
        "中文剧名/中文剧名 第一集.mkv",
        "中文剧名/中文剧名 第二集.mkv",
    );
    let library = Library::new(&[one, two, "中文剧名/中文剧名 第一集.jpg"]).await;
    library.scrape(false).await;
    library.scan().await;
    library.check(&[(one, SCRAPED), (two, SCRAPED)], "after a scan");
    let numbers = "SELECT coalesce(episode_number, '-') FROM movies";
    assert_eq!(library.rig.column(numbers), ["-", "-"]);
}
