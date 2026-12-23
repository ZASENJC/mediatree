//! SQL text and pure helpers ported from `backend/app/database.py`.
//!
//! Everything in this module is a literal transcription, kept separate from the
//! query functions so a reviewer can diff it against Python line by line:
//!
//! | here | Python |
//! |---|---|
//! | [`MAIN_CONTENT_WHERE`] | `database.py:15` |
//! | [`MOVIE_RESPONSE_COLUMNS`] | `database.py:18-24` |
//! | [`display_media_count_expr`] | `database.py:43-64` |
//! | [`escape_like`] | `database.py:35-36` |
//! | [`episode_label`] | `database.py:398-405` |
//! | [`file_title_from_path`] | `database.py:67-69` |
//! | [`decode_json_list`] | `database.py:408-417` |
//! | [`python_round`] | builtin `round()`, DIFF-023 |
//!
//! The constant strings are checked against the B6 goldens
//! (`expr_main_content_where.json`, `expr_display_media_count.json`,
//! `like_escape.json`, `episode_label.json`, `file_title_from_path.json`,
//! `decode_json_list.json`) by the integration tests, so a transcription typo
//! fails the build rather than shifting a query result.

use crate::pyjson::Value;

/// `database.py:15` — the filter every list query starts from.
pub const MAIN_CONTENT_WHERE: &str = "COALESCE(content_role, 'main') != 'special'";

/// `database.py:16` — the same filter for a `movies m` alias.
pub const MAIN_CONTENT_WHERE_M: &str = "COALESCE(m.content_role, 'main') != 'special'";

/// The movies directly in the root of their library, for which a scan stores `.` as Python
/// does (`scanner.py:104`). `NOT` of it is never null (DIFF-122).
pub const IN_LIBRARY_ROOT: &str = "COALESCE(folder_levels, '') IN ('', '.')";

/// [`IN_LIBRARY_ROOT`] for a `folder_levels` that has been read.
#[must_use]
pub fn is_library_root(folder_levels: Option<&str>) -> bool {
    matches!(folder_levels, None | Some("" | "."))
}

/// `database.py:18-24` — the 35 columns every list response carries.
///
/// Note `"cast"` is quoted: it is a SQL keyword. The list does **not** contain
/// `fanart_local`, `javdb_url`, `javdb_thumbnails`, `local_metadata`,
/// `scraper_*`, `source_id`, `bangumi_id`, `javdb_id`, `pending_review`,
/// `review_candidates`, `keywords`, `studios`, `tagline` or `status` —
/// `get_movie_detail` adds those because it uses `SELECT *`.
pub const MOVIE_RESPONSE_COLUMNS: &str =
    "id, path, code, title, original_title, overview, actress, release_date, duration, \
cover_local, cover_remote, javdb_score, javdb_likes, folder_levels, created_at, updated_at, \
media_root, tmdb_id, tmdb_type, tmdb_season, tmdb_episode, episode_title, episode_overview, \
episode_still, episode_still_local, clean_title, episode_number, display_title, \
external_audio_tracks, genre, content_rating, \"cast\", crew, content_role, special_parent_levels";

/// `database.py:26-32` — [`MOVIE_RESPONSE_COLUMNS`] with an `m.` prefix.
pub const MOVIE_RESPONSE_COLUMNS_M: &str = "m.id, m.path, m.code, m.title, m.original_title, m.overview, m.actress, m.release_date, m.duration, \
m.cover_local, m.cover_remote, m.javdb_score, m.javdb_likes, m.folder_levels, m.created_at, m.updated_at, \
m.media_root, m.tmdb_id, m.tmdb_type, m.tmdb_season, m.tmdb_episode, m.episode_title, m.episode_overview, \
m.episode_still, m.episode_still_local, m.clean_title, m.episode_number, m.display_title, \
m.external_audio_tracks, m.genre, m.content_rating, m.\"cast\", m.crew, m.content_role, m.special_parent_levels";

/// The review-queue column list (`database.py:1477-1484`).
///
/// Deliberately different from [`MOVIE_RESPONSE_COLUMNS`]: it adds
/// `pending_review` and `review_candidates` and drops `original_title`'s
/// neighbours such as `actress`… except Python keeps `actress` and
/// `original_title`. The list is transcribed verbatim; the integration test
/// compares the resulting 30 keys against `review_queue.json`.
pub const REVIEW_QUEUE_COLUMNS: &str =
    "id, path, code, title, original_title, overview, actress, duration, \
cover_local, cover_remote, javdb_score, javdb_likes, folder_levels, \
created_at, updated_at, media_root, tmdb_type, tmdb_season, tmdb_episode, \
episode_title, episode_overview, episode_still, episode_still_local, \
clean_title, episode_number, display_title, external_audio_tracks, \
\"cast\", crew, pending_review, review_candidates";

/// `database.py:35-36` — escapes the three characters SQL `LIKE` treats specially.
///
/// Backslash first: doing `%` first would turn `\%` into `\\%`.
#[must_use]
pub fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// A folder and everything below it. Binds the folder, then [`below`].
pub const IN_FOLDER: &str = "(folder_levels=? OR (folder_levels>=? AND folder_levels<?))";

/// The bounds of everything below `folder`, for `column>=? AND column<?`.
///
/// `0` is the character after `/`. Python's `LIKE 'folder/%'` also matches `FOLDER/…`,
/// because SQLite ignores the case of ASCII letters there (DIFF-101).
#[must_use]
pub fn below(folder: &str) -> [String; 2] {
    [format!("{folder}/"), format!("{folder}0")]
}

/// `database.py:43-64` — the `COUNT(DISTINCT …)` that collapses episodes of the
/// same season into one "movie".
///
/// The `""` prefix is what both call sites use (`database.py:781`, `:1224`);
/// `"m"` exists for `MOVIE_RESPONSE_COLUMNS_M`-style aliases and is kept because
/// the golden records both variants.
///
/// Semantics (B6 §0 Q3.1), in the order the SQL evaluates them:
///
/// 1. a row counts as TV when `tmdb_type = 'tv'` **or** `tmdb_episode IS NOT
///    NULL` **or** `episode_number IS NOT NULL` — a `movie` with an
///    `episode_number` is therefore treated as an episode;
/// 2. a non-TV row is its own identity (`movie|<id>`), so 10 films count 10;
/// 3. a TV row's identity is `tv|<media_root>|<identity>|season:<season>`, with
///    `identity` chosen in the order `tmdb_id` → `source_id`+`scraper_source` →
///    `bangumi_id` → `folder_levels`, and `season` falling back to the literal
///    `folder` when `tmdb_season` is NULL.
#[must_use]
pub fn display_media_count_expr(prefix: &str) -> String {
    let col = |name: &str| {
        if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}.{name}")
        }
    };
    let is_tv = format!(
        "({} = 'tv' OR {} IS NOT NULL OR {} IS NOT NULL)",
        col("tmdb_type"),
        col("tmdb_episode"),
        col("episode_number")
    );
    let identity = format!(
        "CASE \
         WHEN {} IS NOT NULL THEN 'tmdb:' || CAST({} AS TEXT) \
         WHEN COALESCE({}, '') != '' THEN 'source:' || COALESCE({}, '') || ':' || {} \
         WHEN COALESCE({}, '') != '' THEN 'bangumi:' || {} \
         ELSE 'folder:' || COALESCE({}, '') \
         END",
        col("tmdb_id"),
        col("tmdb_id"),
        col("source_id"),
        col("scraper_source"),
        col("source_id"),
        col("bangumi_id"),
        col("bangumi_id"),
        col("folder_levels")
    );
    let season = format!("COALESCE(CAST({} AS TEXT), 'folder')", col("tmdb_season"));
    format!(
        "COUNT(DISTINCT CASE \
         WHEN {is_tv} THEN 'tv|' || COALESCE({}, '') || '|' || {identity} || '|season:' || {season} \
         ELSE 'movie|' || CAST({} AS TEXT) \
         END)",
        col("media_root"),
        col("id")
    )
}

/// `database.py:398-405` — `"EP01"`, `"EP09"`, `"EP100"`; width 2 below 100.
///
/// Python's version takes `int | None | str | float`: `None` → `""`, a numeric
/// string is parsed (`"12"` → `"EP12"`), a non-numeric string → `""`, and a
/// float is truncated (`3.9` → `"EP03"`). Negative numbers print as `EP-1`.
#[must_use]
pub fn episode_label(episode: Option<i64>) -> String {
    match episode {
        None => String::new(),
        Some(value) if value < 100 => format!("EP{value:02}"),
        Some(value) => format!("EP{value}"),
    }
}

/// `database.py:67-69` — the file stem, tolerating Windows separators.
///
/// `Path(name).stem` strips only the **last** suffix, so
/// `show.s01e01.mkv` → `show.s01e01`. A dotfile (`".hidden"`) has no stem in
/// pathlib (`Path(".hidden").stem == ".hidden"`), and an empty path yields `""`.
#[must_use]
pub fn file_title_from_path(path: Option<&str>) -> String {
    let name = path
        .unwrap_or("")
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_owned();
    let stem = stem_of(&name);
    if stem.is_empty() {
        name
    } else {
        stem
    }
}

fn stem_of(name: &str) -> String {
    // pathlib: a leading dot is part of the name, not a suffix separator.
    let without_leading_dot = name.strip_prefix('.').unwrap_or(name);
    match without_leading_dot.rfind('.') {
        Some(index) if index > 0 => without_leading_dot[..index].to_owned(),
        _ => without_leading_dot.to_owned(),
    }
}

/// `database.py:408-417` — decodes a JSON TEXT column that should hold an array.
///
/// A non-array JSON value (`{"a":1}`, `5`) becomes `[]`; invalid JSON becomes
/// `[]`; a bare non-string that is already a list is returned as-is.
#[must_use]
pub fn decode_json_list(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) if !text.is_empty() => {
            match crate::pyjson_parse::parse_json(text) {
                Ok(Value::Array(items)) => items,
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// Python's `round()` for the `progress_percent` computations (DIFF-023).
///
/// Python rounds half to **even** (`round(2.5) == 2`, `round(0.5) == 0`), while
/// Rust's `f64::round` rounds half away from zero (`2.5 → 3`). Both
/// `_attach_progress` (`database.py:391`) and the folder tree
/// (`database.py:918`) use Python's variant, so every `.5` boundary would be off
/// by one without this wrapper.
#[must_use]
pub fn python_round(value: f64) -> f64 {
    value.round_ties_even()
}

/// Python's `round()` returning an integer, the form both call sites use.
#[must_use]
pub fn python_round_to_i64(value: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let rounded = python_round(value) as i64;
    rounded
}

/// `database.py:487-491` — the "minutes vs seconds" compatibility branch.
///
/// `if duration and position > duration and duration < 1000: duration *= 60`.
/// The branch exists because an old client sent minutes; it fires on a
/// `duration=0` row when the stored `movies.duration` is small, which is why it
/// must be applied to `float(duration or movie.duration or 0)` rather than to
/// the request value alone.
#[must_use]
pub fn duration_seconds_for_progress(duration: f64, position_seconds: f64) -> f64 {
    let mut duration = duration;
    if duration != 0.0 && position_seconds > duration && duration < 1000.0 {
        duration *= 60.0;
    }
    duration
}

/// Truncates a `f64` the way Python's `int()` does (toward zero), saturating.
#[must_use]
pub fn py_int(value: f64) -> i64 {
    if value.is_nan() {
        return 0;
    }
    if value >= i64::MAX as f64 {
        return i64::MAX;
    }
    if value <= i64::MIN as f64 {
        return i64::MIN;
    }
    #[allow(clippy::cast_possible_truncation)]
    let truncated = value.trunc() as i64;
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_like_matches_python() {
        assert_eq!(escape_like("abc"), "abc");
        assert_eq!(escape_like("100%"), "100\\%");
        assert_eq!(escape_like("a_b"), "a\\_b");
        assert_eq!(escape_like("a\\b"), "a\\\\b");
        assert_eq!(escape_like("50%_a\\b"), "50\\%\\_a\\\\b");
        assert_eq!(escape_like(""), "");
    }

    #[test]
    fn only_real_descendants_are_below_a_folder() {
        let [lower, upper] = below("Show_1");
        let within = |name: &str| *name >= *lower && *name < *upper;
        assert!(["Show_1/S01", "Show_1/剧/S01", "Show_1/\u{10ffff}"]
            .into_iter()
            .all(within));
        // DIFF-101
        assert!(![
            "Show_1",
            "show_1/S01",
            "Show_10/S01",
            "Show_1.5/S01",
            "ShowX1/S01"
        ]
        .into_iter()
        .any(within));
    }

    #[test]
    fn episode_label_matches_python() {
        assert_eq!(episode_label(Some(1)), "EP01");
        assert_eq!(episode_label(Some(9)), "EP09");
        assert_eq!(episode_label(Some(10)), "EP10");
        assert_eq!(episode_label(Some(99)), "EP99");
        assert_eq!(episode_label(Some(100)), "EP100");
        assert_eq!(episode_label(Some(101)), "EP101");
        assert_eq!(episode_label(Some(0)), "EP00");
        assert_eq!(episode_label(Some(-1)), "EP-1");
        assert_eq!(episode_label(None), "");
    }

    #[test]
    fn file_title_from_path_matches_python() {
        assert_eq!(
            file_title_from_path(Some("/media/x/bonus-trailer.mkv")),
            "bonus-trailer"
        );
        assert_eq!(
            file_title_from_path(Some("/media/x/show.s01e01.mkv")),
            "show.s01e01"
        );
        assert_eq!(file_title_from_path(Some("/media/x/noext")), "noext");
        assert_eq!(file_title_from_path(Some("C:\\media\\x\\win.mkv")), "win");
        assert_eq!(file_title_from_path(Some("")), "");
        assert_eq!(file_title_from_path(None), "");
    }

    #[test]
    fn python_round_is_round_half_to_even() {
        assert_eq!(python_round(0.5), 0.0);
        assert_eq!(python_round(1.5), 2.0);
        assert_eq!(python_round(2.5), 2.0);
        assert_eq!(python_round(3.5), 4.0);
        assert_eq!(python_round_to_i64(2.5), 2);
        assert_eq!(python_round_to_i64(3.5), 4);
        assert_eq!(python_round_to_i64(15.0), 15);
    }

    #[test]
    fn duration_branch_multiplies_small_durations() {
        assert_eq!(duration_seconds_for_progress(95.0, 5000.0), 5700.0);
        assert_eq!(duration_seconds_for_progress(1200.0, 100.0), 1200.0);
        // `duration=0` never multiplies, even when position is large.
        assert_eq!(duration_seconds_for_progress(0.0, 100.0), 0.0);
        // A duration >= 1000 is seconds already.
        assert_eq!(duration_seconds_for_progress(2000.0, 5000.0), 2000.0);
    }

    #[test]
    fn decode_json_list_matches_python() {
        assert_eq!(
            decode_json_list(Some(&Value::String("[1,2]".to_owned()))),
            vec![Value::Int(1), Value::Int(2)]
        );
        assert_eq!(
            decode_json_list(Some(&Value::String("{\"a\":1}".to_owned()))),
            Vec::<Value>::new()
        );
        assert_eq!(
            decode_json_list(Some(&Value::String("not json".to_owned()))),
            Vec::<Value>::new()
        );
        assert_eq!(
            decode_json_list(Some(&Value::String(String::new()))),
            Vec::<Value>::new()
        );
        assert_eq!(decode_json_list(Some(&Value::Int(5))), Vec::<Value>::new());
        assert_eq!(decode_json_list(None), Vec::<Value>::new());
    }
}
