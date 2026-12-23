//! Golden tests against `fixtures/golden/scan` over the fixture library.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::*;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

fn golden(file: &str) -> Value {
    let path = repo().join("fixtures/golden").join(file);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn media() -> String {
    repo().join("fixtures/media").to_str().unwrap().to_owned()
}

/// Golden paths are relative, with `.` for the media root.
fn absolute(root: &str, relative: &Value) -> String {
    match relative.as_str().unwrap() {
        "." | "" => root.to_owned(),
        path => join(root, path),
    }
}

fn relative(root: &str, path: Option<String>) -> Value {
    path.map_or(Value::Null, |path| {
        path.strip_prefix(&format!("{root}/")).unwrap().into()
    })
}

#[test]
fn constants() {
    let file = golden("scan/constants.json");
    let sorted = |items: &[&str]| {
        let mut items = items.to_vec();
        items.sort_unstable();
        json!(items)
    };
    let folders = &file["folders"];
    assert_eq!(sorted(&COVER_NAMES), folders["COVER_NAMES_sorted"]);
    assert_eq!(sorted(&artwork::NFO_NAMES), folders["NFO_NAMES_sorted"]);
    assert_eq!(sorted(&folders::SKIP_DIRS), folders["SKIP_DIRS_sorted"]);
    assert_eq!(
        sorted(&folders::SPECIAL_DIR_NAMES),
        folders["SPECIAL_DIR_NAMES_sorted"]
    );
    let covers = &file["covers"];
    assert_eq!(sorted(&artwork::IMAGE_EXTS), covers["IMAGE_EXTS_sorted"]);
    assert_eq!(
        sorted(&artwork::EPISODE_IMAGE_MARKERS),
        covers["EPISODE_IMAGE_MARKERS"]
    );
    let videos = &file["scanner"]["VIDEO_EXTS_sorted"];
    assert_eq!(sorted(&mt_naming::VIDEO_EXTS), *videos);
}

/// Git does not keep empty directories.
fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn write(root: &Path, name: &str, content: &[u8]) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn folder_names() {
    for row in golden("scan/should_skip_dir.json")["results"]
        .as_array()
        .unwrap()
    {
        assert_eq!(
            should_skip_dir(row["input"].as_str().unwrap()),
            row["should_skip"],
            "{row}"
        );
    }
    let years = golden("scan/extract_year_from_name.json");
    for key in ["results", "fixture_directories"] {
        for row in years[key].as_array().unwrap() {
            let year = extract_year_from_name(row["input"].as_str().unwrap());
            assert_eq!(json!(year), row["year"], "{row}");
        }
    }
    for row in golden("scan/detect_special_parent_levels.json")["results"]
        .as_array()
        .unwrap()
    {
        let levels = detect_special_parent_levels(row["input"].as_str().unwrap());
        assert_eq!(json!(levels), row["result"], "{row}");
    }
}

/// Folders whose only picture is the still of one episode, and the cover above them. Python
/// took the still for all (DIFF-134).
const WITH_A_STILL: [(&str, Option<&str>); 2] = [
    (
        "Anime/葬送的芙莉莲/Season 1",
        Some("Anime/葬送的芙莉莲/poster.jpg"),
    ),
    ("中文目录/电视剧/第一季", None),
];

#[test]
fn covers_and_nfo_files() {
    let (disk, root) = (DiskFs, media());
    let mut dirs = DirCache::new(&disk);
    let mut covers = CoverFinder::default();
    let mut cover = |dirs: &mut DirCache<'_>, dir: &str, root: &str| {
        let found = covers.find(dirs, &join(dir, "Unrelated.mkv"), root, false);
        found.named.or(found.other)
    };
    let file = golden("scan/cover_and_nfo_lookup.json");
    let expected = |row: &Value, result: &str| {
        let dir = row["dir"].as_str().unwrap();
        let mut stills = WITH_A_STILL.iter();
        match stills.find(|(folder, _)| dir.starts_with(folder)) {
            Some((_, above)) if result == "find_cover_recursive" => json!(above),
            Some(_) => Value::Null,
            None => row[result].clone(),
        }
    };
    let mut checked = 0;
    for row in file["directories"].as_array().unwrap() {
        let dir = absolute(&root, &row["dir"]);
        let cover = relative(&root, cover(&mut dirs, &dir, &dir));
        assert_eq!(cover, expected(row, "find_cover"), "{row}");
        let nfo = relative(&root, find_nfo_file(&mut dirs, &dir, true));
        assert_eq!(nfo, row["find_nfo_file"], "{row}");
        checked += usize::from(exists(&dir));
    }
    assert!(checked >= 35);
    for row in file["recursive_from_each_dir"].as_array().unwrap() {
        let dir = absolute(&root, &row["dir"]);
        if exists(&dir) {
            let cover = relative(&root, cover(&mut dirs, &dir, &root));
            assert_eq!(cover, expected(row, "find_cover_recursive"), "{row}");
        }
    }
}

/// `named` or (`other`) for the first of the files.
#[test]
fn diff_134_a_picture_is_the_cover_of_its_own_video() {
    let cases: [(&[&str], &str); 17] = [
        // Films.
        (
            &["F/Film.mkv", "F/poster.jpg", "F/Film.jpg"],
            "F/poster.jpg",
        ),
        (
            &["F/Film.mkv", "F/Film-poster.jpg", "poster.jpg"],
            "F/Film-poster.jpg",
        ),
        (&["F/Film.mkv", "F/Film.png"], "F/Film.png"),
        (&["F/Film.mkv", "folder.jpg", "F/scene.jpg"], "folder.jpg"),
        (&["F/Film.mkv", "F/scene.jpg"], "(F/scene.jpg)"),
        (&["F/Film.mkv", "scene.jpg"], "(scene.jpg)"),
        (&["F/Film.mkv", "F/scene.webp"], "-"),
        (&["F/Film B.mkv", "F/Film A.mkv", "F/Film A.jpg"], "-"),
        // Episodes. A poster of the show is better than the still.
        (
            &["S/1/S S01E01.mkv", "S/1/S S01E01.jpg", "S/poster.jpg"],
            "S/poster.jpg",
        ),
        (
            &["S/1/S S01E01.mkv", "S/1/S S01E01.jpg", "S/1/A.jpg"],
            "(S/1/S S01E01.jpg)",
        ),
        (
            &["S/1/S S01E01.mkv", "S/1/S S01E01.still.jpg"],
            "(S/1/S S01E01.still.jpg)",
        ),
        (
            &["S/1/S S01E02.mkv", "S/1/S S01E01.mkv", "S/1/S S01E01.jpg"],
            "-",
        ),
        (
            &[
                "S/1/S S01E02.mkv",
                "S/1/S S01E01.mkv",
                "S/1/S S01E01.still.jpg",
            ],
            "-",
        ),
        // The video of the still is gone.
        (&["S/1/S S01E02.mkv", "S/1/S S01E01.still.jpg"], "-"),
        (
            &[
                "S/1/S S01E02.mkv",
                "S/1/S S01E01.still.jpg",
                "S/1/scene.jpg",
            ],
            "(S/1/scene.jpg)",
        ),
        (
            &["S/1/sp/Menu.mkv", "S/1/S S01E01.mkv", "S/1/S S01E01.jpg"],
            "-",
        ),
        (
            &["S/1/sp/Menu.mkv", "S/1/S S01E01.mkv", "S/1/scene.jpg"],
            "(S/1/scene.jpg)",
        ),
    ];
    for (files, expected) in cases {
        let temp = tempfile::tempdir().unwrap();
        for name in files {
            std::fs::create_dir_all(temp.path().join(name).parent().unwrap()).unwrap();
            write(temp.path(), name, b"");
        }
        let root = temp.path().to_str().unwrap();
        let (video, is_episode) = (join(root, files[0]), files[0].contains("S01E"));
        let mut dirs = DirCache::new(&DiskFs);
        let found = CoverFinder::default().find(&mut dirs, &video, root, is_episode);
        let name = |path: String| path[root.len() + 1..].to_owned();
        let covers = match (found.named.map(name), found.other.map(name)) {
            (Some(named), None) => named,
            (None, Some(other)) => format!("({other})"),
            (None, None) => "-".to_owned(),
            both => panic!("{both:?}"),
        };
        assert_eq!(covers, expected, "{files:?}");
    }
    for (picture, video, is_named) in [
        ("poster.jpg", "Film.mkv", true),
        ("Film-poster.webp", "Film.mkv", true),
        ("Film.still.jpg", "Film.mkv", false),
        ("scene.jpg", "Film.mkv", false),
        ("poster.jpg", "S S01E01.mkv", true),
        ("S S01E01-thumb.jpg", "S S01E01.mkv", false),
        ("剧名 第一集.jpg", "剧名 第一集.mkv", false),
        ("第一滴血.jpg", "第一滴血.mkv", true),
    ] {
        let [picture, video] = [picture, video].map(|name| join("/m/F", name));
        let found = is_named_cover(&picture, &video);
        assert_eq!(found, is_named, "{picture}");
    }
    assert!(!is_named_cover("0123456789abcdef", "/m/F/Film.mkv"));
}

// DIFF-094
#[test]
fn cover_choice_is_fixed() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_str().unwrap();
    let film = join(path, "Film.mkv");
    let mut left: Vec<_> = COVER_NAMES.iter().rev().copied().collect();
    left.extend(["b.jpg", "a.jpg", "0.png"]);
    for name in &left {
        write(folder.path(), name, b"");
    }
    let find = || CoverFinder::default().find(&mut DirCache::new(&DiskFs), &film, path, false);
    let mut chosen = Vec::new();
    while !left.is_empty() {
        let covers = find();
        let is_named = covers.named.is_some();
        let cover = covers.named.or(covers.other).unwrap();
        let name = split_path(&cover).1.to_owned();
        assert_eq!(is_named, COVER_NAMES.contains(&name.as_str()), "{name}");
        std::fs::remove_file(cover).unwrap();
        left.retain(|other| *other != name);
        chosen.push(name);
    }
    let expected: Vec<_> = COVER_NAMES
        .into_iter()
        .chain(["a.jpg", "b.jpg", "0.png"])
        .collect();
    assert_eq!(chosen, expected);
    assert_eq!(find(), Covers::default());
}

fn nfo_json(nfo: &Nfo) -> Value {
    let mut fields = json!({
        "nfo_type": nfo.nfo_type,
        "title": nfo.title,
        "original_title": nfo.original_title,
        "plot": nfo.plot,
        "year": nfo.year,
        "premiered": nfo.premiered,
        "rating": nfo.rating,
        "runtime": nfo.runtime,
        "genre": nfo.genre,
        "actors": (!nfo.actors.is_empty()).then_some(&nfo.actors),
        "director": nfo.director,
        "studio": nfo.studio,
    });
    fields
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    fields
}

#[test]
fn nfo_files() {
    let root = media();
    for row in golden("scan/parse_nfo.json")["results"].as_array().unwrap() {
        let nfo = parse_nfo(&DiskFs, &absolute(&root, &row["file"]));
        let fields = nfo.as_ref().map_or_else(|| json!({}), nfo_json);
        assert_eq!(fields, row["expected_after_diff_045"], "{row}");
    }
    let disk = DiskFs;
    let mut dirs = DirCache::new(&disk);
    for row in golden("scan/local_metadata.json")["results"]
        .as_array()
        .unwrap()
    {
        let folder = absolute(&root, &row["dir"]);
        let name = row["folder_name"].as_str().unwrap();
        let metadata = build_local_metadata(&mut dirs, &folder, name, true);
        let mut fields = json!({});
        if let Some(nfo) = &metadata.nfo {
            fields["nfo"] = nfo_json(nfo);
        }
        if let Some(year) = metadata.detected_year {
            fields["detected_year"] = year.into();
        }
        assert_eq!(fields, row["expected_after_diff_045"], "{row}");
    }
}

// DIFF-093
#[test]
fn an_episode_nfo_does_not_describe_its_neighbours() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_str().unwrap();
    write(folder.path(), "S01E01.nfo", b"");
    let find = |lone_video| {
        find_nfo_file(&mut DirCache::new(&DiskFs), path, lone_video)
            .map(|nfo| split_path(&nfo).1.to_owned())
    };
    assert_eq!(find(true).as_deref(), Some("S01E01.nfo"));
    assert_eq!(find(false), None);
    write(folder.path(), "tvshow.nfo", b"");
    assert_eq!(find(false).as_deref(), Some("tvshow.nfo"));
}

#[test]
fn unusual_nfo_files() {
    let folder = tempfile::tempdir().unwrap();
    let parse = |content: &[u8]| {
        write(folder.path(), "movie.nfo", content);
        parse_nfo(&DiskFs, folder.path().join("movie.nfo").to_str().unwrap())
    };
    let title = |content: &[u8]| parse(content).and_then(|nfo| nfo.title);

    assert_eq!(
        title(b"\xef\xbb\xbf<movie><title> A </title></movie>").as_deref(),
        Some("A")
    );
    let utf16: Vec<u8> =
        "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-16\"?><movie><title>片</title></movie>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
    assert_eq!(title(&utf16).as_deref(), Some("片"));
    let gbk = b"<?xml version='1.0' encoding='GBK'?><movie><title>\xc6\xac</title></movie>";
    assert_eq!(title(gbk).as_deref(), Some("片"));
    let mixed = b"<movie><title>a<!-- c -->b<i>c</i>d</title><set><title>x</title></set></movie>";
    assert_eq!(title(mixed).as_deref(), Some("ab"));

    let odd = parse(b"<Movie><year>2o19</year><rating>nan</rating><runtime>136 min</runtime><premiered>soon</premiered><genre/></Movie>").unwrap();
    assert_eq!(
        odd,
        Nfo {
            nfo_type: "movie".into(),
            ..Nfo::default()
        }
    );

    assert_eq!(parse(b""), None);
    assert_eq!(parse(b"<movie><title>\xff</title></movie>"), None);
    assert_eq!(parse(b"<movie><title>A</title>"), None);
    let entity = b"<!DOCTYPE m [<!ENTITY x SYSTEM \"file:///etc/hostname\">]><movie><title>&x;</title></movie>";
    assert_eq!(parse(entity), None);
    assert_eq!(parse(&vec![b' '; 5 << 20]), None);
}

#[test]
fn diff_122_a_film_among_others_only_has_the_covers_named_after_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| join(folder.path().to_str().unwrap(), name);
    let others = [
        "poster.jpg",
        "cover.jpg",
        "folder.jpg",
        "Dune-poster.jpg",
        "Dune (2021) 2.jpg",
        "dune (2021).jpg",
        "Dune (2021).nfo",
    ];
    for name in others {
        write(folder.path(), name, b"");
    }
    let own = [
        "Dune (2021)-poster.png",
        "Dune (2021).poster.jpg",
        "Dune (2021)-cover.webp",
        "Dune (2021).jpg",
        "Dune (2021).jpeg",
        "Dune (2021)-thumb.jpg",
        "Dune (2021)-fanart.jpg",
        "Dune (2021).backdrop.jpg",
    ];
    for name in own {
        write(folder.path(), name, b"");
    }
    let find = || Covers::own(&mut DirCache::new(&DiskFs), &path("Dune (2021).mkv"), false).named;
    for name in own {
        assert_eq!(find(), Some(path(name)));
        std::fs::remove_file(path(name)).unwrap();
    }
    assert_eq!(find(), None);
}

#[test]
fn episode_stills() {
    let file = golden("scan/find_local_episode_still.json");
    let (disk, root) = (DiskFs, media());
    let mut dirs = DirCache::new(&disk);
    for row in file["fixture_cases"].as_array().unwrap() {
        let still = find_local_episode_still(&mut dirs, &absolute(&root, &row["video"]));
        assert_eq!(relative(&root, still), row["result"], "{row}");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_str().unwrap();
    for row in file["synthetic_cases"].as_array().unwrap() {
        let dir = row["dir"].as_str().unwrap();
        std::fs::create_dir(temp.path().join(dir)).unwrap();
        for name in row["created_files"].as_array().unwrap() {
            write(temp.path(), &join(dir, name.as_str().unwrap()), b"");
        }
        let video = join(&join(root, dir), row["video"].as_str().unwrap());
        let still = relative(root, find_local_episode_still(&mut dirs, &video));
        // Python's pick among several extensions changed between restarts.
        let expected = match dir {
            "with_all_exts" => "with_all_exts/movie.jpg".into(),
            "multi_ext_same_marker" => "multi_ext_same_marker/movie.still.jpg".into(),
            _ => row["result"].clone(),
        };
        assert_eq!(still, expected, "{row}");
    }
}

fn track_json(track: &AudioTrack) -> Value {
    json!({
        "codec": track.codec,
        "format": track.codec,
        "is_external": true,
        "language": track.language,
        "name": track.name,
        "source": "external",
        "title": track.title,
    })
}

#[test]
fn external_audio() {
    let file = golden("scan/find_external_audio_tracks.json");
    let (disk, root) = (DiskFs, media());
    let mut dirs = DirCache::new(&disk);
    for row in file["fixture_cases"].as_array().unwrap() {
        let tracks = find_external_audio_tracks(&mut dirs, &absolute(&root, &row["video"]));
        assert_eq!(tracks.len(), row["track_count"], "{row}");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_str().unwrap();
    for row in file["synthetic_cases"].as_array().unwrap() {
        let dir = row["dir"].as_str().unwrap();
        let mut files = vec![row["video"].as_str().unwrap()];
        files.extend(
            row["siblings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap()),
        );
        if row["single_video_folder"] == false {
            files.push("another.mkv");
        }
        for name in files {
            write(temp.path(), &join(dir, name), b"");
        }
        let video = join(&join(root, dir), row["video"].as_str().unwrap());
        let tracks = find_external_audio_tracks(&mut dirs, &video);
        let fields: Vec<_> = tracks.iter().map(track_json).collect();
        assert_eq!(json!(fields), row["tracks"], "{row}");
    }
    for row in file["subtitle_dir_cases"].as_array().unwrap() {
        let dir = row["dir"].as_str().unwrap();
        let created = row["created"][0].as_str().unwrap();
        write(temp.path(), &join(dir, created), b"");
        let video = join(&join(root, dir), row["video"].as_str().unwrap());
        write(temp.path(), &join(dir, row["video"].as_str().unwrap()), b"");
        let (folder, name) = split_path(&video);
        let audio = FolderAudio::collect(&mut dirs, folder);
        // The golden run used a case-insensitive disk; here the real name is found.
        assert_eq!(audio.paths(), [join(&join(root, dir), created)], "{row}");
        assert_eq!(audio.tracks_for(name).len(), row["track_count"], "{row}");
    }
}

#[test]
fn hard_links_are_listed_once() {
    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), "movie.mkv", b"");
    write(temp.path(), "movie.mka", b"");
    std::fs::create_dir(temp.path().join("Subs")).unwrap();
    std::fs::hard_link(
        temp.path().join("movie.mka"),
        temp.path().join("Subs/movie.mka"),
    )
    .unwrap();
    std::os::unix::fs::symlink("missing", temp.path().join("movie.aac")).unwrap();
    let video = join(temp.path().to_str().unwrap(), "movie.mkv");
    let tracks = find_external_audio_tracks(&mut DirCache::new(&DiskFs), &video);
    assert_eq!(tracks.len(), 1);
}

#[test]
fn sidecar_scores_and_languages() {
    let file = golden("playback_subtitles/external_matching.json");
    let stem = |name: &str| mt_naming::py::path_stem(name).to_owned();
    let mut scored = 0;
    for row in file["fixtures"].as_array().unwrap() {
        let video = RelatedName::new(row["video_stem"].as_str().unwrap());
        assert_eq!(json!(video.episode()), row["video_episode"], "{row}");
        // DIFF-116: ` - 01` is an episode and not part of the title.
        let series = row["video_series_key"].as_str().unwrap();
        let series = match series.strip_prefix("sousou no frieren ") {
            Some("01" | "02") => "sousou no frieren",
            _ => series,
        };
        assert_eq!(video.series, series, "{row}");
        for candidate in row["scores"].as_array().unwrap() {
            let related = RelatedName::new(&stem(candidate["candidate"].as_str().unwrap()));
            assert_eq!(
                match_score(&video, &related),
                candidate["raw_score"],
                "{candidate}"
            );
            scored += 1;
        }
        for track in row["matched"].as_array().unwrap() {
            let name = track["name"].as_str().unwrap();
            assert_eq!(guess_language(&stem(name)), track["language"], "{track}");
        }
    }
    assert!(scored > 0);
}

#[test]
fn diff_116_half_an_episode_gets_no_files_of_the_whole_one() {
    let name = |name: &str| RelatedName::new(mt_naming::py::path_stem(name));
    let whole = name("[G] Show - 12 [1080p].mkv");
    let half = name("[G] Show - 12.5 [1080p].mkv");
    let subtitles = [
        name("[G] Show - 12.chs.ass"),
        name("[G] Show - 12.5.chs.ass"),
    ];
    assert_eq!((whole.episode(), half.episode()), (Some(12), None));
    assert!(match_score(&whole, &subtitles[0]) > 0 && match_score(&half, &subtitles[1]) > 0);
    assert_eq!(match_score(&whole, &subtitles[1]), 0);
    assert_eq!(match_score(&half, &subtitles[0]), 0);
}

// DIFF-038
#[test]
fn subtitles_match_videos_without_an_ordinary_name() {
    for episode in ["S01E05", "EP05", "EP.05", "第5话"] {
        let video = RelatedName::new(&format!("Show.{episode}"));
        assert_eq!(video.episode(), Some(5), "{episode}");
        let score = |stem: &str| match_score(&video, &RelatedName::new(stem));
        assert_eq!(score(&format!("Show.{episode}")), 120, "{episode}");
        assert_eq!(score(&format!("Show.{episode}.zh")), 116, "{episode}");
        assert!(score(&format!("Show.{episode}.1080p.zh")) > 0, "{episode}");
        assert_eq!(score("Show.S01E06.zh"), 0, "{episode}");
    }
}

#[test]
fn mounts_are_found_in_the_table_of_the_kernel() {
    let table = "\
22 1 0:20 / / rw,relatime - ext4 /dev/sda1 rw
30 22 0:31 / /media rw shared:1 - ext4 /dev/sdb1 rw
31 30 0:32 / /media/a\\040b\\134c rw master:2 - nfs nas:/x rw
32 22 0:33 / /media2/disk rw - ext4 /dev/sdc1 rw
33 30 0:34 / /media/anime/disk rw - tmpfs tmpfs rw
";
    let below = |real: &str, root: &str| fs::mounts_below(table, real, root);
    let all = ["/media", "/media/a b\\c", "/media/anime/disk"];
    assert_eq!(below("/media", "/media"), all);
    // The library is reached through a link.
    assert_eq!(below("/media/anime", "/links/tv/"), ["/links/tv/disk"]);
    assert_eq!(below("/", "/").len(), 5);
    assert_eq!(below("/other", "/other"), [""; 0]);
    if cfg!(target_os = "linux") {
        assert!(DiskFs.mounts("/").unwrap().contains(&"/".to_owned()));
    }
}

// DIFF-130
#[test]
fn diff_130_ids_in_nfo_files() {
    let folder = tempfile::tempdir().unwrap();
    let ids = |root: &str, inside: &str| {
        let content = format!("<{root}>{inside}</{root}>");
        write(folder.path(), "movie.nfo", content.as_bytes());
        let path = folder.path().join("movie.nfo");
        let nfo = parse_nfo(&DiskFs, path.to_str().unwrap()).unwrap();
        (nfo.tmdb_id, nfo.imdb_id)
    };
    let imdb = |id: &str| Some(id.to_owned());
    for (inside, expected) in [
        (
            r#"<uniqueid type="imdb">tt0133093</uniqueid><uniqueid type="tmdb" default="true"> 603 </uniqueid>"#,
            (Some(603), imdb("tt0133093")),
        ),
        (r#"<uniqueid type="TMDB">603</uniqueid>"#, (Some(603), None)),
        (
            "<tmdbid>603</tmdbid><imdbid>TT0133093</imdbid>",
            (Some(603), imdb("tt0133093")),
        ),
        ("<imdb_id>tt0133093</imdb_id>", (None, imdb("tt0133093"))),
        (
            r#"<id TMDB="603">tt0133093</id>"#,
            (Some(603), imdb("tt0133093")),
        ),
        (
            r#"<id IMDB="tt0133093" TMDB="603">78874</id>"#,
            (Some(603), imdb("tt0133093")),
        ),
        // The first one that is an id counts.
        (
            "<tmdbid></tmdbid><tmdbid>0</tmdbid><tmdbid>603</tmdbid>",
            (Some(603), None),
        ),
        // Whose ids these are is not said, or it is another source.
        ("<id>603</id>", (None, None)),
        ("<uniqueid>603</uniqueid>", (None, None)),
        (r#"<uniqueid type="unknown">603</uniqueid>"#, (None, None)),
        (
            r#"<uniqueid type="tvdb">78874</uniqueid><tvdbid>1</tvdbid>"#,
            (None, None),
        ),
        (r#"<uniqueid type="tmdbSet">2344</uniqueid>"#, (None, None)),
        ("<tmdbid>abc</tmdbid><imdbid>603</imdbid>", (None, None)),
        // The ids of the actors.
        (
            "<actor><tmdbid>6384</tmdbid><id>tt0000206</id></actor>",
            (None, None),
        ),
    ] {
        assert_eq!(ids("movie", inside), expected, "{inside}");
    }
}

// DIFF-130
#[test]
fn diff_130_the_nfo_of_one_video() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["a.nfo", "movie.nfo"] {
        write(folder.path(), name, b"");
    }
    let find = |video: &str| {
        let path = folder.path().join(video);
        let found = find_video_nfo(&mut DirCache::new(&DiskFs), path.to_str().unwrap());
        found.map(|nfo| split_path(&nfo).1.to_owned())
    };
    assert_eq!(find("a.mkv").as_deref(), Some("a.nfo"));
    assert_eq!(find("b.mkv"), None);
}
