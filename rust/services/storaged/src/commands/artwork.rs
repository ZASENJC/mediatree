//! `artwork.*`: cover and backdrop columns (`scanner.py:486-496`, `:1535`, `:1722`,
//! `main.py:714-760`). Files are downloaded and stored before any of these run.

use rusqlite::Transaction;
use storage_api::args::{
    SetCoverLocal, SetFolderBackdrop, SetFolderCover, SetMovieCover, CHOSEN_COVER,
};
use storage_api::{ErrorCode, StoragedError};

use super::{invalid, main_subtree, run, subtree, Context, Outcome, MAIN_ONLY};

/// `artwork.set_cover_local`, for a scraped cover. The address check keeps a slow download from
/// replacing one that a newer scrape or the user chose meanwhile. The user may also have
/// chosen the same address.
pub fn set_cover_local(
    tx: &Transaction<'_>,
    args: &SetCoverLocal,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let sql = format!(
        "UPDATE movies SET cover_local=? \
         WHERE id=? AND media_root=? AND cover_remote=? AND {MAIN_ONLY} \
           AND COALESCE(cover_local, '') NOT LIKE '{CHOSEN_COVER}%'"
    );
    let mut updated = 0;
    for id in &args.movie_ids {
        updated += run(
            tx,
            &sql,
            rusqlite::params![args.cover_local, id, args.media_root, args.cover_remote],
        )?;
    }
    Ok(Outcome::updated(updated))
}

/// `artwork.set_movie_cover`. An extra may be chosen explicitly, so roles do not matter.
pub fn set_movie_cover(
    tx: &Transaction<'_>,
    args: &SetMovieCover,
) -> Result<Outcome, StoragedError> {
    if args.cover_local.is_empty() {
        return Err(invalid("`cover_local` is required"));
    }
    let updated = run(
        tx,
        "UPDATE movies SET cover_local=?, cover_remote=?, updated_at=datetime('now') WHERE id=?",
        rusqlite::params![args.cover_local, args.cover_remote, args.movie_id],
    )?;
    if updated == 0 {
        return Err(StoragedError::new(ErrorCode::NotFound, "Movie not found"));
    }
    Ok(Outcome::updated(updated))
}

/// `artwork.set_folder_cover`; `updated: 0` means the folder has no movie to change.
pub fn set_folder_cover(
    tx: &Transaction<'_>,
    args: &SetFolderCover,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let [folder, lower, upper, root] = subtree(&args.folder_levels, &args.media_root);
    let updated = run(
        tx,
        &format!(
            "UPDATE movies SET cover_remote=?, cover_local=?, updated_at=datetime('now') \
             WHERE {}",
            main_subtree()
        ),
        rusqlite::params![
            args.cover_remote,
            args.cover_local,
            folder,
            lower,
            upper,
            root
        ],
    )?;
    Ok(Outcome::updated(updated))
}

/// `artwork.set_folder_backdrop`; `updated: 0` means the folder has no movie to change.
pub fn set_folder_backdrop(
    tx: &Transaction<'_>,
    args: &SetFolderBackdrop,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let [folder, lower, upper, root] = subtree(&args.folder_levels, &args.media_root);
    let updated = run(
        tx,
        &format!(
            "UPDATE movies SET fanart_local=?, updated_at=datetime('now') WHERE {}",
            main_subtree()
        ),
        rusqlite::params![args.fanart_local, folder, lower, upper, root],
    )?;
    Ok(Outcome::updated(updated))
}
