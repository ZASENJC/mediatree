//! Typed arguments of the commands other modules build.
//!
//! A module serializes one of these into [`crate::CmdRequest::args`]; storaged
//! deserializes the same type, so a renamed field is a compile error on both sides.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Tells an absent key (`None`) from an explicit `null` (`Some(None)`).
pub fn present<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `scan.upsert_movies`: the rows of one walk batch, in walk order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpsertMovies {
    /// The rows; keep one request to a few hundred.
    pub items: Vec<UpsertItem>,
}

/// One scanned file, with the column names of Python's item dict.
///
/// On an existing main row an absent value keeps the stored one, except for `code`,
/// `folder_levels`, `local_metadata`, `media_root`, `content_role` and
/// `special_parent_levels`, which every scan overwrites.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[allow(missing_docs)]
pub struct UpsertItem {
    /// The row's identity, inside `media_root`.
    pub path: String,
    pub code: String,
    /// Replaces a stored title only when that one is an empty string.
    pub title: Option<String>,
    pub actress: Option<String>,
    pub release_date: Option<String>,
    pub duration: Option<i64>,
    /// The path of a picture that goes before a scraped cover, but not before one that the
    /// user has chosen (DIFF-134).
    pub cover_local: Option<String>,
    /// The path of a picture for a movie that has no other cover. A stored path from the
    /// library that is neither of the two is removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_cover: Option<String>,
    pub cover_remote: Option<String>,
    pub fanart_local: Option<String>,
    /// Stored as `fanart_local` when that one is empty.
    pub backdrop_url: Option<String>,
    pub javdb_url: Option<String>,
    pub javdb_score: Option<f64>,
    pub javdb_likes: Option<i64>,
    pub javdb_thumbnails: Option<String>,
    pub folder_levels: Option<String>,
    /// JSON text; absent means `{}`.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub local_metadata: Option<Option<String>>,
    /// Must be the leased library.
    pub media_root: String,
    pub tmdb_type: Option<String>,
    pub tmdb_season: Option<i64>,
    pub tmdb_episode: Option<i64>,
    pub episode_title: Option<String>,
    pub episode_still: Option<String>,
    pub episode_still_local: Option<String>,
    pub clean_title: Option<String>,
    pub episode_number: Option<i64>,
    pub display_title: Option<String>,
    /// JSON text; absent means `[]` for a new row.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub external_audio_tracks: Option<Option<String>>,
    /// `main` or `special`; an extra never keeps scraped metadata.
    pub content_role: Option<String>,
    pub special_parent_levels: Option<String>,
    /// Overwrites the stored time when it is not empty.
    pub created_at: Option<String>,
}

/// `scan.register_libraries`: media roots found on disk at startup or by the watcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterLibraries {
    /// The configured roots that exist.
    pub media_roots: Vec<String>,
}

/// `scan.remove_movies`: removes rows whose files are gone, after saving them for
/// `scan.restore_movies` (DIFF-121).
///
/// The mount-safety guards run in the scan module, before it sends this.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoveMovies {
    /// The scanned library; must match the lease scope.
    pub media_root: String,
    /// The rows, at most as many as one upsert may carry. One that belongs to another
    /// library rejects the whole command.
    pub movies: Vec<RemovedFile>,
    /// Which guards were applied and what they measured, for the audit log.
    pub guard_report: Map<String, Value>,
}

/// One row to remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedFile {
    /// `movies.id`.
    pub id: i64,
    /// The stored path; a row that has another one by now stays.
    pub path: String,
    /// How to recognise the file under another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<Fingerprint>,
    /// The path of a row that has the same file, or a better version of it. It gets the tags
    /// and categories as well, and the progress unless it has some of its own. A progress that
    /// was given away does not come back with the removed movie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heir: Option<String>,
}

/// What the last scan saw of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[allow(missing_docs)]
pub struct Fingerprint {
    pub size: u64,
    pub mtime_ns: i64,
    pub inode: u64,
}

/// `scan.restore_movies`: brings back movies whose files have reappeared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreMovies {
    /// The scanned library; must match the lease scope.
    pub media_root: String,
    /// At most as many as one upsert may carry.
    pub movies: Vec<RestoredFile>,
}

/// One movie to bring back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredFile {
    /// The name `mt_store::removed::list` gave it.
    pub entry: String,
    /// Where the file is now. A row that is already there is replaced if only scans have
    /// written to it; otherwise nothing changes.
    pub path: String,
    /// The row that is there, if it has to go although it has more than that. It is removed
    /// as by `scan.remove_movies`, and its heir can only be the movie that comes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<RemovedFile>,
    /// As in [`MovieMove::forget_scraped`].
    pub forget_scraped: bool,
}

/// `scan.move_movies`: gives rows the new path of their renamed file.
///
/// Ids stay, and with them progress, favorites, tags and categories.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveMovies {
    /// The scanned library; must match the lease scope.
    pub media_root: String,
    /// At most [`MAX_MOVES`](crate::MAX_MOVES), each with its own id and target. They all
    /// happen at once, so files may have swapped names.
    pub moves: Vec<MovieMove>,
}

/// One renamed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieMove {
    /// The movie. Together with `from` this keeps a request that is sent twice from moving
    /// another one.
    pub id: i64,
    /// The stored path.
    pub from: String,
    /// The path to store. A row of this library that has it is replaced if only scans have
    /// written to it, but not to this movie. Otherwise both stay.
    pub to: String,
    /// Removes scraped data and everything read from the old name.
    pub forget_scraped: bool,
}

/// `user_state.save_progress_with_watched`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SaveProgress {
    /// The movie being played.
    pub movie_id: i64,
    /// Seconds.
    #[serde(default)]
    pub position: f64,
    /// Seconds; absent or zero falls back to the stored duration.
    #[serde(default)]
    pub duration: Option<f64>,
}

/// `metadata.apply_scraped`: writes one scraped result to a folder and its descendants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyScraped {
    /// The library; must match the lease scope.
    pub media_root: String,
    /// The folder, matched literally together with its descendants.
    pub folder_levels: String,
    /// The scraped dict with Python's key names; unknown keys are ignored.
    pub fields: Map<String, Value>,
    /// `true` overwrites, `false` fills in and keeps existing values.
    #[serde(default)]
    pub replace: bool,
    /// Writes only the columns `fields` names and binds `cast` / `crew` strings as they
    /// are, for copying one folder's stored row to its siblings (DIFF-075).
    #[serde(default)]
    pub provided_only: bool,
    /// What the details page falls back to; absent leaves that table alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub javdb_cache: Option<JavdbCache>,
}

/// One `javdb_cache` row, stored in the same transaction as the movies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JavdbCache {
    /// The `movies.code` it belongs to; an existing row is replaced.
    pub code: String,
    /// The parsed page with Python's key names. An empty object removes the row.
    pub data: Map<String, Value>,
}

/// `metadata.apply_movie`: writes one scraped result to exactly one main movie.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyMovie {
    /// The selected movie.
    pub movie_id: i64,
    /// The library the caller read the movie from; a mismatch is a conflict.
    pub media_root: String,
    /// The scraped dict with Python's key names; unknown keys are ignored.
    pub fields: Map<String, Value>,
    /// `true` overwrites, `false` fills in and keeps existing values.
    #[serde(default)]
    pub replace: bool,
    /// Episode data for this movie, written after `fields`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<EpisodeWrite>,
    /// Absent leaves the review flag alone, `null` clears it, a string queues the movie
    /// for review with that JSON as its candidates.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub review: Option<Option<String>>,
    /// What the details page falls back to; absent leaves that table alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub javdb_cache: Option<JavdbCache>,
}

/// `metadata.match_episodes`: per-episode data for the movies of one folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchEpisodes {
    /// The library; must match the lease scope.
    pub media_root: String,
    /// The folder the movies were selected from; rows outside it are left alone.
    pub folder_levels: String,
    /// One entry per matched movie.
    pub episodes: Vec<EpisodeEntry>,
}

/// One movie of [`MatchEpisodes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpisodeEntry {
    /// The movie to write.
    pub movie_id: i64,
    /// What to write.
    #[serde(flatten)]
    pub write: EpisodeWrite,
}

/// The two independent halves of an episode match.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EpisodeWrite {
    /// Episode identity and texts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<EpisodeCore>,
    /// Episode credits, already encoded as JSON text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<EpisodeCredits>,
}

/// The identity is always written; an empty text keeps the stored one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EpisodeCore {
    /// The TMDB series id.
    pub tmdb_id: i64,
    /// The TMDB season number.
    pub tmdb_season: i64,
    /// The TMDB episode number.
    pub tmdb_episode: i64,
    /// The episode title.
    #[serde(default)]
    pub episode_title: Option<String>,
    /// The episode overview.
    #[serde(default)]
    pub episode_overview: Option<String>,
    /// The remote still.
    #[serde(default)]
    pub episode_still: Option<String>,
    /// The cached still.
    #[serde(default)]
    pub episode_still_local: Option<String>,
}

/// Episode credits as they are stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EpisodeCredits {
    /// `movies.cast`.
    pub cast: String,
    /// `movies.crew`.
    pub crew: String,
}

/// `metadata.mark_pending_review`: queues exactly one folder level for review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkPendingReview {
    /// The library; must match the lease scope.
    pub media_root: String,
    /// The folder; descendants are not touched.
    pub folder_levels: String,
    /// The candidates, already encoded as JSON text.
    pub review_json: String,
}

/// `metadata.clear_scraped`: removes a library's scraped metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClearScraped {
    /// The library; must match the lease scope.
    pub media_root: String,
    /// Why, because only one of the two also empties the review queue (DIFF-062).
    pub reason: ClearReason,
}

/// Why a library is being cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearReason {
    /// The user asked to clear scraped data.
    ExplicitClear,
    /// The library's scraper was set to `none`.
    ScraperDisabled,
}

/// What a scraper manifest contributes to `scraper_plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// The unique plugin name.
    pub name: String,
    /// The version.
    pub version: String,
    /// The display label.
    pub label: String,
    /// The description.
    #[serde(default)]
    pub description: String,
    /// Supported media types, in manifest order.
    #[serde(default)]
    pub supported_media_types: Vec<String>,
    /// The entry point file.
    pub entrypoint: String,
    /// The entry class.
    pub class_name: String,
}

/// `metadata.plugins.upsert`: registers an uploaded plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUpsert {
    /// The manifest.
    pub manifest: PluginManifest,
    /// Where the files were unpacked.
    pub installed_path: String,
    /// Whether it starts enabled.
    #[serde(default)]
    pub enabled: bool,
    /// The last load error.
    #[serde(default)]
    pub error: String,
}

/// `metadata.plugins.sync_builtin`: brings the built-in rows in line with the manifests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSyncBuiltin {
    /// Every built-in manifest this build ships.
    pub manifests: Vec<PluginManifest>,
}

/// `metadata.plugins.set_enabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSetEnabled {
    /// The plugin.
    pub name: String,
    /// The new state; enabling clears the recorded error.
    pub enabled: bool,
}

/// `metadata.plugins.record_error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecordError {
    /// The plugin.
    pub name: String,
    /// The message, already shortened by the caller.
    pub error: String,
}

/// `metadata.plugins.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDelete {
    /// The plugin.
    pub name: String,
}

/// `artwork.set_cover_local`: records a downloaded scrape cover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetCoverLocal {
    /// The library the scrape ran in.
    pub media_root: String,
    /// The movies that scrape wrote, as `metadata.apply_*` returned them.
    pub movie_ids: Vec<i64>,
    /// The downloaded address. A movie whose cover address has changed since is skipped,
    /// so a late download never replaces a newer or manual choice.
    pub cover_remote: String,
    /// The bare cache key.
    pub cover_local: String,
}

/// The bare cache key of a cover that the user chose by its address starts with this. Those
/// of scraped covers do not, and both have an address (DIFF-134).
pub const CHOSEN_COVER: &str = "user-";

/// `artwork.set_movie_cover`: a cover the user chose for one movie.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMovieCover {
    /// The movie; an extra may be selected explicitly.
    pub movie_id: i64,
    /// The bare cache key, with [`CHOSEN_COVER`] in front if there is an address.
    pub cover_local: String,
    /// The chosen address, or `None` for an upload.
    #[serde(default)]
    pub cover_remote: Option<String>,
}

/// `artwork.set_folder_cover`: a cover the user chose for a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetFolderCover {
    /// The library.
    pub media_root: String,
    /// The folder, matched literally together with its descendants.
    pub folder_levels: String,
    /// The chosen address.
    pub cover_remote: String,
    /// The bare cache key.
    pub cover_local: String,
}

/// `artwork.set_folder_backdrop`: a backdrop the user chose for a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetFolderBackdrop {
    /// The library.
    pub media_root: String,
    /// The folder, matched literally together with its descendants.
    pub folder_levels: String,
    /// The chosen address.
    pub fanart_local: String,
}

/// `catalog.library_passwords.upgrade`: replaces a legacy hash after it verified.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeLibraryPassword {
    /// The library.
    pub media_root: String,
    /// The hash that verified; a password changed meanwhile is kept.
    pub previous_hash: String,
    /// The replacement in the current format.
    pub password_hash: String,
}

impl std::fmt::Debug for UpgradeLibraryPassword {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UpgradeLibraryPassword")
            .field("media_root", &self.media_root)
            .finish_non_exhaustive()
    }
}
