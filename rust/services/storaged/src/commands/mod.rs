//! The command bodies: every statement that changes `browser.db`.
//!
//! A body receives an open transaction and plain data, so it can neither reach the
//! network nor start a process while the write lock is held (DIFF-008).

pub mod artwork;
pub mod catalog;
pub mod episodes;
pub mod json;
pub mod library;
mod memberships;
pub mod metadata;
pub mod moves;
pub mod plugins;
pub mod removed;
pub mod scan;
pub mod user_state;

use mt_store::sql::{below, IN_FOLDER};
use rusqlite::Transaction;
use serde::de::DeserializeOwned;
use serde_json::{json, Value as Json};
use storage_api::{args, CommandName, ErrorCode, Scope, StoragedError};

use crate::log::Field;
use crate::removed::Archive;

/// The main-content predicate; a NULL role is a main row.
pub(crate) const MAIN_ONLY: &str = "COALESCE(content_role, 'main') != 'special'";

/// The main movies of one folder and its descendants, in one library. Binds [`subtree`].
pub(crate) fn main_subtree() -> String {
    format!("{IN_FOLDER} AND media_root=? AND {MAIN_ONLY}")
}

/// The values for [`IN_FOLDER`] and `media_root`.
pub(crate) fn subtree(folder_levels: &str, media_root: &str) -> [String; 4] {
    let [lower, upper] = below(folder_levels);
    [
        folder_levels.to_owned(),
        lower,
        upper,
        media_root.to_owned(),
    ]
}

/// What one command did.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// The command's result payload.
    pub result: Json,
    /// Rows touched.
    pub rows: u64,
    /// An audit line to write once the transaction has committed.
    pub audit: Option<Audit>,
    /// The movies this has brought back: their `Archive::key` and the id they have now.
    pub restored: Vec<(String, i64)>,
    /// The ids of the rows this has put into the archive with all they had.
    pub archived: Vec<i64>,
}

impl Outcome {
    /// A result and the rows it touched.
    #[must_use]
    pub fn new(result: Json, rows: u64) -> Self {
        Self {
            result,
            rows,
            audit: None,
            restored: Vec::new(),
            archived: Vec::new(),
        }
    }

    /// The common `{"updated": n}` result.
    #[must_use]
    pub fn updated(rows: u64) -> Self {
        Self::new(json!({ "updated": rows }), rows)
    }
}

/// A deferred audit line.
#[derive(Debug, Clone, PartialEq)]
pub struct Audit {
    /// The log message.
    pub message: &'static str,
    /// Its fields.
    pub fields: Vec<Field>,
}

/// What a body may know about the request besides its arguments.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The lease scope, for scoped commands.
    pub scope: Option<&'a Scope>,
    /// `ENABLE_BUILTIN_SCRAPER_PLUGINS`.
    pub builtin_scrapers: bool,
    /// The removed movies.
    pub archive: &'a Archive,
}

impl Context<'_> {
    /// Checks that `media_root` names a library, and the leased one when there is a lease.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidArguments`] for an empty root, [`ErrorCode::ScopeMismatch`]
    /// when the lease covers another library.
    pub fn check_root(&self, media_root: &str) -> Result<(), StoragedError> {
        if media_root.is_empty() {
            return Err(invalid("media_root required"));
        }
        match self.scope {
            Some(scope) if *scope != Scope::library(media_root)? => Err(StoragedError::new(
                ErrorCode::ScopeMismatch,
                format!("the lease covers `{scope}`, but the arguments name `{media_root}`"),
            )),
            _ => Ok(()),
        }
    }
}

/// Runs one command body.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] when `args` is not the declared shape, or whatever the
/// body reports; the caller rolls the transaction back.
pub fn execute(
    tx: &Transaction<'_>,
    command: CommandName,
    args: &Json,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    use CommandName as C;
    match command {
        C::ScanUpsertMovies => scan::upsert_movies(tx, &parse(command, args)?, ctx),
        C::ScanRemoveMovies => removed::remove_movies(tx, &parse(command, args)?, ctx),
        C::ScanRestoreMovies => removed::restore_movies(tx, &parse(command, args)?, ctx),
        C::ScanMoveMovies => moves::move_movies(tx, &parse(command, args)?, ctx),
        C::ScanRegisterLibraries => library::register(tx, &parse(command, args)?, ctx),
        C::UserStateSaveProgressWithWatched => {
            user_state::save_progress(tx, &parse(command, args)?)
        }

        C::MetadataApplyScraped => metadata::apply_scraped(tx, &parse(command, args)?, ctx),
        C::MetadataApplyMovie => metadata::apply_movie(tx, &parse(command, args)?, ctx),
        C::MetadataMarkPendingReview => {
            metadata::mark_pending_review(tx, &parse(command, args)?, ctx)
        }
        C::MetadataClearScraped => metadata::clear_scraped(tx, &parse(command, args)?, ctx),
        C::MetadataMatchEpisodes => episodes::match_episodes(tx, &parse(command, args)?, ctx),
        C::MetadataPluginsUpsert => plugins::upsert(tx, &parse(command, args)?),
        C::MetadataPluginsSyncBuiltin => plugins::sync_builtin(tx, &parse(command, args)?, ctx),
        C::MetadataPluginsSetEnabled => plugins::set_enabled(tx, &parse(command, args)?),
        C::MetadataPluginsRecordError => plugins::record_error(tx, &parse(command, args)?),
        C::MetadataPluginsDelete => {
            let args: args::PluginDelete = parse(command, args)?;
            plugins::delete(tx, &args.name, ctx)
        }

        C::ArtworkSetCoverLocal => artwork::set_cover_local(tx, &parse(command, args)?, ctx),
        C::ArtworkSetMovieCover => artwork::set_movie_cover(tx, &parse(command, args)?),
        C::ArtworkSetFolderCover => artwork::set_folder_cover(tx, &parse(command, args)?, ctx),
        C::ArtworkSetFolderBackdrop => {
            artwork::set_folder_backdrop(tx, &parse(command, args)?, ctx)
        }

        C::CatalogSetupSave => library::setup_save(tx, &parse(command, args)?, ctx),
        C::CatalogLibrarySettingsSave => library::settings_save(tx, &parse(command, args)?, ctx),
        C::CatalogLibraryPasswordsSet => library::password_set(tx, &parse(command, args)?, ctx),
        C::CatalogLibraryPasswordsUpgrade => library::password_upgrade(tx, &parse(command, args)?),
        C::CatalogFolderEdit => catalog::folder_edit(tx, &parse(command, args)?, ctx),
        C::CatalogFolderDelete => catalog::folder_delete(tx, &parse(command, args)?, ctx),
        C::CatalogFolderSetWatched => catalog::folder_set_watched(tx, &parse(command, args)?),
        C::CatalogFolderSpecialsSet => catalog::folder_specials_set(tx, &parse(command, args)?),
        C::CatalogMovieEdit => catalog::movie_edit(tx, &parse(command, args)?),
        C::CatalogMovieDelete => catalog::movie_delete(tx, &parse(command, args)?),
        C::CatalogTagsAdd => catalog::tags_add(tx, &parse(command, args)?),
        C::CatalogTagsRemove => catalog::tags_remove(tx, &parse(command, args)?),
        C::CatalogCategoriesCreate | C::CatalogCategoriesUpdate => {
            catalog::categories_save(tx, &parse(command, args)?)
        }
        C::CatalogCategoriesDelete => catalog::categories_delete(tx, &parse(command, args)?),
        C::CatalogReviewApprove => catalog::review_approve(tx, &parse(command, args)?),
        C::CatalogReviewClear => catalog::review_clear(tx),

        C::LeaseAcquire
        | C::LeaseRenew
        | C::LeaseRelease
        | C::AdminSnapshot
        | C::AdminRestore
        | C::AdminMigrate => Err(invalid(format!(
            "`{}` does not run inside a write transaction",
            command.as_str()
        ))),
    }
}

/// Deserializes one command's arguments.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`], naming the command.
pub(crate) fn parse<T: DeserializeOwned>(
    command: CommandName,
    args: &Json,
) -> Result<T, StoragedError> {
    T::deserialize(args).map_err(|error| invalid(format!("{}: {error}", command.as_str())))
}

pub(crate) fn invalid(message: impl Into<String>) -> StoragedError {
    StoragedError::new(ErrorCode::InvalidArguments, message)
}

/// `Ok(None)` only for a missing row; every other failure is an error.
pub(crate) fn optional<T>(result: rusqlite::Result<T>) -> Result<Option<T>, StoragedError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(crate::error::sqlite_error(error)),
    }
}

/// Runs one statement and returns the number of rows it changed.
pub(crate) fn run(
    tx: &Transaction<'_>,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<u64, StoragedError> {
    let mut statement = tx.prepare_cached(sql).map_err(crate::error::sqlite_error)?;
    let changed = statement
        .execute(params)
        .map_err(crate::error::sqlite_error)?;
    Ok(changed as u64)
}
