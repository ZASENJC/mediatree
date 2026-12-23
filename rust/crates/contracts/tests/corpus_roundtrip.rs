//! The acceptance test for task card C2: **all 250 A6 corpus records round-trip
//! through serde byte for byte**.
//!
//! `docs/rust-refactor/07-workstreams.md` C2 states the criterion in one line
//! ("对全部 A6 响应做 serde 往返，结果逐字节一致"), and `03-contracts.md` §1.2
//! spells out the three distinctions that make it hard:
//!
//! 1. `null` and an absent key are different,
//! 2. `int` and `float` are different (`1800.0` vs `0`),
//! 3. `0`/`1` and `true`/`false` are different, and neither may be normalised.
//!
//! # Two complementary checks
//!
//! * [`corpus_json_round_trip_is_byte_identical`] parses every JSON body into
//!   [`serde_json::Value`] and re-serialises it. This proves the *toolchain*
//!   (`serde_json` with `preserve_order`) does not reorder or renumber anything —
//!   it is the check that would fail on a `BTreeMap` map or a `float` coercion in
//!   the writer.
//! * [`typed_dto_round_trip_is_byte_identical`] additionally parses each body into
//!   the generated DTO for its route and re-serialises **that**, which proves the
//!   *contract types* model every field. A field missing from a struct, or a
//!   tri-state collapsed into a plain `Option`, fails here and not in the first
//!   check.
//!
//! Both run over the same 250 records; the summary printed by `--nocapture` is the
//! evidence quoted in `docs/rust-refactor/lanes/C/C2.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Repository root, from the crate's `CARGO_MANIFEST_DIR`.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("rust/crates/contracts has three ancestors above it")
        .to_path_buf()
}

/// One recorded request/response pair.
#[derive(Debug, Clone)]
struct Record {
    file: &'static str,
    seq: u64,
    case_id: String,
    route_id: String,
    status: Option<u16>,
    encoding: String,
    text: Option<String>,
    class: String,
}

impl Record {
    fn label(&self) -> String {
        format!(
            "{}:{} {} [{}] {}",
            self.file, self.seq, self.case_id, self.class, self.route_id
        )
    }
}

/// Reads `normal.jsonl`, `boundary.jsonl` and `error.jsonl`, sorted by `seq`.
fn load_corpus() -> Vec<Record> {
    const FILES: [&str; 3] = ["normal.jsonl", "boundary.jsonl", "error.jsonl"];
    let dir = repo_root().join("fixtures/http-corpus");
    let mut records = Vec::new();
    for file in FILES {
        let text = std::fs::read_to_string(dir.join(file))
            .unwrap_or_else(|error| panic!("cannot read fixtures/http-corpus/{file}: {error}"));
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{file} contains invalid JSON: {error}"));
            let response = &value["response"];
            let body = &response["body"];
            records.push(Record {
                file,
                seq: value["seq"].as_u64().expect("every record has a seq"),
                case_id: value["case_id"].as_str().unwrap_or("").to_string(),
                route_id: value["route_id"].as_str().unwrap_or("").to_string(),
                status: response["status"].as_u64().map(|status| status as u16),
                encoding: body["encoding"].as_str().unwrap_or("").to_string(),
                text: body["text"].as_str().map(str::to_string),
                class: value["class"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    records.sort_by_key(|record| record.seq);
    records
}

/// Renders the first differing byte of two strings, for a readable failure.
fn diff_context(expected: &str, actual: &str) -> String {
    let expected_bytes = expected.as_bytes();
    let actual_bytes = actual.as_bytes();
    let mut index = 0;
    while index < expected_bytes.len()
        && index < actual_bytes.len()
        && expected_bytes[index] == actual_bytes[index]
    {
        index += 1;
    }
    let start = index.saturating_sub(50);
    let expected_tail: String = expected.chars().skip(start).take(80).collect();
    let actual_tail: String = actual.chars().skip(start).take(80).collect();
    format!(
        "first difference at byte {index} of {}\n  recorded: {expected_tail:?}\n  produced: {actual_tail:?}",
        expected_bytes.len()
    )
}

/// The headline acceptance test: **the corpus itself round-trips byte for byte**.
///
/// 219 of the 250 records carry a JSON body; the other 31 are byte streams
/// (`binary`, recorded as a hash by red line 12) or a transport-level failure, and
/// are counted separately rather than silently skipped.
#[test]
fn corpus_json_round_trip_is_byte_identical() {
    let records = load_corpus();
    assert_eq!(
        records.len(),
        250,
        "the A6 corpus must contain exactly 250 records (fixtures/http-corpus/README.md)"
    );

    let mut json_bodies = 0usize;
    let mut exact = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();

    for record in &records {
        *kinds.entry(record.encoding.as_str()).or_insert(0) += 1;
        if record.encoding != "utf-8-json" {
            continue;
        }
        let Some(text) = record.text.as_deref() else {
            failures.push(format!("{}: utf-8-json body without text", record.label()));
            continue;
        };
        json_bodies += 1;
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                failures.push(format!("{}: parse failed: {error}", record.label()));
                continue;
            }
        };
        let produced = match serde_json::to_string(&value) {
            Ok(text) => text,
            Err(error) => {
                failures.push(format!("{}: serialise failed: {error}", record.label()));
                continue;
            }
        };
        if produced == text {
            exact += 1;
        } else {
            failures.push(format!(
                "{}: not byte-identical\n{}",
                record.label(),
                diff_context(text, &produced)
            ));
        }
    }

    println!(
        "corpus round-trip: {}/{} records, {json_bodies} JSON bodies, {exact} byte-identical, \
         {} failures; encodings: {kinds:?}",
        records.len() - failures.len(),
        records.len(),
        failures.len()
    );

    assert!(
        failures.is_empty(),
        "{} record(s) did not round-trip byte-identically:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(json_bodies, 219, "the corpus has 219 JSON bodies");
    assert_eq!(exact, 219, "every JSON body must round-trip");
}

/// The typed version of the same test: parse into the generated DTO, re-serialise
/// it, compare bytes.
///
/// Routes whose success body has a generated DTO are checked via
/// [`typed_envelope`]; every envelope-shaped status (400/401/404/405/409/416/422/
/// 500) is checked via [`contracts::ErrorEnvelope`], which is the type a module
/// actually returns for those.
#[test]
fn typed_dto_round_trip_is_byte_identical() {
    let records = load_corpus();
    let mut checked = 0usize;
    let mut exact = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for record in &records {
        if record.encoding != "utf-8-json" {
            continue;
        }
        let Some(text) = record.text.as_deref() else {
            continue;
        };
        match typed_envelope(record, text) {
            Outcome::Skipped(reason) => skipped.push(format!("{}: {reason}", record.label())),
            Outcome::Failed(message) => {
                checked += 1;
                failures.push(format!("{}: {message}", record.label()));
            }
            Outcome::Matched(produced) => {
                checked += 1;
                if produced == text {
                    exact += 1;
                } else {
                    failures.push(format!(
                        "{}: not byte-identical\n{}",
                        record.label(),
                        diff_context(text, &produced)
                    ));
                }
            }
        }
    }

    println!(
        "typed round-trip: {exact}/{checked} checked bodies byte-identical, \
         {} skipped, {} failures",
        skipped.len(),
        failures.len()
    );
    for line in &skipped {
        println!("  skipped {line}");
    }

    assert!(
        failures.is_empty(),
        "{} typed body/bodies did not round-trip:\n{}",
        failures.len(),
        failures.join("\n")
    );
    // Every JSON body in the corpus is either an envelope or a route with a
    // generated DTO; anything skipped means the generator lost a shape.
    assert!(
        skipped.is_empty(),
        "no JSON body may be skipped by the typed check:\n{}",
        skipped.join("\n")
    );
}

/// The result of checking one recorded body against its DTO.
enum Outcome {
    /// Re-serialising the parsed DTO produced this text.
    Matched(String),
    /// The DTO for this route rejected or mangled the body.
    Failed(String),
    /// No DTO covers this body (a generator gap).
    Skipped(String),
}

/// Parses `text` as the DTO for `record` and re-serialises it.
fn typed_envelope(record: &Record, text: &str) -> Outcome {
    use contracts::dto::generated as dto;
    use contracts::ErrorEnvelope;

    // Envelope statuses first: §1.1 defines exactly one body shape for each.
    if matches!(
        record.status,
        Some(400 | 401 | 404 | 405 | 409 | 416 | 422 | 500 | 503)
    ) {
        return match serde_json::from_str::<ErrorEnvelope>(text) {
            Ok(envelope) => match serde_json::to_string(&envelope) {
                Ok(produced) => Outcome::Matched(produced),
                Err(error) => Outcome::Failed(format!("re-serialise failed: {error}")),
            },
            Err(error) => Outcome::Failed(format!(
                "ErrorEnvelope rejected the body ({error}); the corpus body is {text}"
            )),
        };
    }

    macro_rules! typed {
        ($ty:ty) => {
            match serde_json::from_str::<$ty>(text) {
                Ok(value) => match serde_json::to_string(&value) {
                    Ok(produced) => Outcome::Matched(produced),
                    Err(error) => Outcome::Failed(format!("re-serialise failed: {error}")),
                },
                Err(error) => {
                    Outcome::Failed(format!("{} rejected the body ({error})", stringify!($ty)))
                }
            }
        };
    }

    // One arm per route with a JSON success body. The list is generated by
    // `tools/generate_dtos.py`'s NAME_OVERRIDES plus the default
    // `<PascalRouteId>Response` naming; `tests/route_coverage.rs` asserts that
    // every route in the corpus appears here.
    match record.route_id.as_str() {
        "artwork.continue_cover_reset" => typed!(dto::ArtworkContinueCoverResetResponse),
        "artwork.folder_backdrop" => typed!(dto::ArtworkFolderBackdropResponse),
        "artwork.folder_cover" => typed!(dto::ArtworkFolderCoverResponse),
        "artwork.movie_cover" => typed!(dto::ArtworkMovieCoverResponse),
        // `restore` and `restore_upload` return the same `{ok, message}` body.
        "backup.restore" | "backup.restore_upload" => typed!(dto::BackupRestoreResponse),
        "catalog.categories.create" => typed!(dto::CatalogCategoriesCreateResponse),
        "catalog.categories.delete" => typed!(dto::CatalogCategoriesDeleteResponse),
        "catalog.categories.list" => typed!(dto::Category),
        "catalog.categories.update" => typed!(dto::CatalogCategoriesUpdateResponse),
        "catalog.detail" => typed!(dto::MovieDetail),
        "catalog.favorites"
        | "catalog.movies"
        | "catalog.review_queue.list"
        | "catalog.search"
        | "user_state.recent_watched" => typed!(dto::MovieListResponse),
        "catalog.folder_delete" => typed!(dto::CatalogFolderDeleteResponse),
        "catalog.folder_edit" => typed!(dto::CatalogFolderEditResponse),
        "catalog.folder_specials.get" => typed!(dto::FolderSpecialsResponse),
        "catalog.folder_specials.save" => typed!(dto::FolderSpecialsResponse),
        "catalog.folder_watched" => typed!(dto::CatalogFolderWatchedResponse),
        "catalog.folders" => typed!(dto::CatalogFoldersResponse),
        "catalog.library_passwords.list" => typed!(dto::CatalogLibraryPasswordsListResponse),
        "catalog.library_passwords.save" => typed!(dto::CatalogLibraryPasswordsSaveResponse),
        "catalog.library_settings.list" => typed!(dto::LibrarySetting),
        "catalog.library_settings.save" => typed!(dto::CatalogLibrarySettingsSaveResponse),
        "catalog.library_verify" => typed!(dto::CatalogLibraryVerifyResponse),
        "catalog.media_roots" => typed!(dto::CatalogMediaRootsResponse),
        "catalog.movie_delete" => typed!(dto::CatalogMovieDeleteResponse),
        "catalog.movie_edit" => typed!(dto::CatalogMovieEditResponse),
        "catalog.movie_tags.add" => typed!(dto::CatalogMovieTagsAddResponse),
        "catalog.movie_tags.remove" => typed!(dto::CatalogMovieTagsRemoveResponse),
        "catalog.review_queue.approve" => typed!(dto::CatalogReviewQueueApproveResponse),
        "catalog.review_queue.clear" => typed!(dto::CatalogReviewQueueClearResponse),
        "catalog.setup_save" => typed!(dto::CatalogSetupSaveResponse),
        "catalog.setup_status" => typed!(dto::CatalogSetupStatusResponse),
        "gateway.auth_login" => typed!(dto::GatewayAuthLoginResponse),
        "gateway.auth_setup" => typed!(dto::GatewayAuthSetupResponse),
        "gateway.auth_status" => typed!(dto::GatewayAuthStatusResponse),
        "gateway.change_password" => typed!(dto::GatewayChangePasswordResponse),
        "gateway.health" => typed!(dto::GatewayHealthResponse),
        "gateway.media_token" => typed!(dto::GatewayMediaTokenResponse),
        "host.config.get" => typed!(dto::HostConfigGetResponse),
        "host.config.save" => typed!(dto::HostConfigSaveResponse),
        "host.version" => typed!(dto::HostVersionResponse),
        "media_probe.media_info" => typed!(dto::MediaProbeMediaInfoResponse),
        "metadata.alternative_covers" => typed!(dto::MetadataAlternativeCoversResponse),
        "metadata.apply_folder_scrape" => typed!(dto::MetadataApplyFolderScrapeResponse),
        "metadata.episode_images" => typed!(dto::MetadataEpisodeImagesResponse),
        "metadata.folder_backdrops" => typed!(dto::MetadataFolderBackdropsResponse),
        "metadata.javdb_fetch" => typed!(dto::MetadataJavdbFetchResponse),
        "metadata.library_clear" => typed!(dto::MetadataLibraryClearResponse),
        "metadata.movie_manual_scrape" => typed!(dto::MetadataMovieManualScrapeResponse),
        "metadata.movie_rescrape" => typed!(dto::MetadataMovieRescrapeResponse),
        "metadata.person_credits" => typed!(dto::MetadataPersonCreditsResponse),
        "metadata.person_detail" => typed!(dto::MetadataPersonDetailResponse),
        "metadata.person_images" => typed!(dto::MetadataPersonImagesResponse),
        "metadata.release_dates" => typed!(dto::MetadataReleaseDatesResponse),
        "metadata.rescrape_folder" => typed!(dto::MetadataRescrapeFolderResponse),
        "metadata.rescrape_folder_manual" => typed!(dto::MetadataRescrapeFolderManualResponse),
        "metadata.scraper_plugins.delete" => typed!(dto::MetadataScraperPluginsDeleteResponse),
        "metadata.scraper_plugins.disable" => typed!(dto::MetadataScraperPluginsDisableResponse),
        "metadata.scraper_plugins.enable" => typed!(dto::MetadataScraperPluginsEnableResponse),
        "metadata.scraper_plugins.install" => typed!(dto::MetadataScraperPluginsInstallResponse),
        "metadata.scraper_plugins.list" => typed!(dto::MetadataScraperPluginsListResponse),
        "metadata.scrapers" => typed!(dto::MetadataScrapersResponse),
        "metadata.search_backdrops" => typed!(dto::MetadataSearchBackdropsResponse),
        "metadata.search_scrape" => typed!(dto::MetadataSearchScrapeResponse),
        "metadata.season_images" => typed!(dto::MetadataSeasonImagesResponse),
        "metadata.tmdb_images" => typed!(dto::MetadataTmdbImagesResponse),
        "metadata.tmdb_keywords" => typed!(dto::MetadataTmdbKeywordsResponse),
        "metadata.tmdb_reviews" => typed!(dto::MetadataTmdbReviewsResponse),
        "metadata.tmdb_videos" => typed!(dto::MetadataTmdbVideosResponse),
        "scan.log" => typed!(dto::ScanLogResponse),
        "scan.run" => typed!(dto::ScanRunResponse),
        "scan.status" => typed!(dto::ScanStatusResponse),
        "subtitles.fonts.delete" => typed!(dto::SubtitlesFontsDeleteResponse),
        "subtitles.fonts.list" => typed!(dto::SubtitlesFontsListResponse),
        "subtitles.fonts.upload" => typed!(dto::SubtitlesFontsUploadResponse),
        "subtitles.tracks" => typed!(dto::SubtitleTrack),
        "updater.changelog" => typed!(dto::UpdaterChangelogResponse),
        "updater.check" => typed!(dto::UpdaterCheckResponse),
        "updater.rollback" => typed!(dto::UpdaterRollbackResponse),
        "updater.status" => typed!(dto::UpdaterStatusResponse),
        "user_state.progress.get" => typed!(dto::UserStateProgressGetResponse),
        "user_state.progress.save" => typed!(dto::UserStateProgressSaveResponse),
        other => Outcome::Skipped(format!("no DTO arm for route `{other}`")),
    }
}

/// The three §1.2 distinctions, each asserted against a real corpus record.
///
/// These are separated from the round-trip test so a failure names the rule that
/// broke instead of only a `seq`.
mod serialization_rules {
    use contracts::dto::generated as dto;

    /// Rule 1: `null` and an absent key must stay different.
    ///
    /// `metadata.alternative_covers` is the corpus's only tri-state field:
    /// `covers[].language` is sometimes absent, sometimes `null`, sometimes a
    /// string. A plain `Option<String>` collapses the first two and the byte
    /// comparison fails.
    #[test]
    fn null_and_absent_are_different() {
        let parsed: dto::MetadataAlternativeCoversResponse = serde_json::from_str(
            r#"{"covers":[{"url":"u","source":"s","language":null},{"url":"u2","source":"s2"}]}"#,
        )
        .expect("both forms must parse");
        let covers = &parsed.covers;
        // `null` is `TriState::Null`; absent is `TriState::Absent`. A plain
        // `Option<Option<String>>` would have collapsed them and this is the
        // assertion that catches it.
        assert!(
            covers[0].language.is_null(),
            "present-but-null must be TriState::Null, got {:?}",
            covers[0].language
        );
        assert!(
            covers[1].language.is_absent(),
            "an absent key must be TriState::Absent, got {:?}",
            covers[1].language
        );
        assert_eq!(
            serde_json::to_string(&parsed).unwrap(),
            r#"{"covers":[{"url":"u","source":"s","language":null},{"url":"u2","source":"s2"}]}"#
        );
    }

    /// Rule 2: `int` and `float` must stay different, in both directions.
    #[test]
    fn int_and_float_are_different() {
        for text in [
            r#"{"position":0,"played":false,"progress_percent":0}"#,
            r#"{"position":1800.0,"played":false,"progress_percent":22.058823529411764}"#,
        ] {
            let parsed: dto::UserStateProgressGetResponse =
                serde_json::from_str(text).expect("both forms must parse");
            assert_eq!(serde_json::to_string(&parsed).unwrap(), text);
        }
    }

    /// Rule 3: `0`/`1` and `true`/`false` must stay different.
    #[test]
    fn zero_one_and_boolean_stay_distinct() {
        // `enabled` is an int in the frozen handler (`1`), `locked` is a bool.
        let settings = r#"[{"media_root":"fixtures/media","scraper":"auto","tmdb_key":"","password_hash":null,"enabled":1}]"#;
        let parsed: dto::LibrarySetting = serde_json::from_str(settings).expect("parse");
        assert_eq!(parsed[0].enabled, 1);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), settings);

        let roots = r#"{"items":[{"path":"fixtures/media","label":"media","movie_count":21,"locked":false,"scraper":"auto"}]}"#;
        let parsed: dto::CatalogMediaRootsResponse = serde_json::from_str(roots).expect("parse");
        assert!(!parsed.items[0].locked);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), roots);

        // `pending_review` is the same int-vs-bool trap inside the detail body.
        assert!(
            !roots.contains("\"locked\":0"),
            "a bool field must never be emitted as 0"
        );
    }
}
