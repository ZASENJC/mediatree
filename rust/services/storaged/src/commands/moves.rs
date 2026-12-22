//! `scan.move_movies` (DIFF-111): Python stored a renamed file as a new movie.

use rusqlite::Transaction;
use serde_json::json;
use storage_api::args::{MoveMovies, MovieMove};
use storage_api::{ErrorCode, StoragedError, MAX_UPSERT_ITEMS};

use super::metadata::FORGET_SCRAPED;
use super::{invalid, run, Audit, Context, Outcome};

/// A title that came from the old name goes; the upsert that follows stores the new one.
const MOVE: &str = "UPDATE movies SET path=?1, \
     title=CASE WHEN scraper_source IS NULL AND title=clean_title THEN NULL ELSE title END \
     WHERE path=?2 AND media_root=?3 AND NOT EXISTS (SELECT 1 FROM movies WHERE path=?1)";

/// `scan.move_movies`. A target that already has a row is skipped, and both rows stay as
/// they are: either may have progress and favorites.
pub fn move_movies(
    tx: &Transaction<'_>,
    args: &MoveMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    if args.moves.len() > MAX_UPSERT_ITEMS {
        return Err(invalid(format!(
            "at most {MAX_UPSERT_ITEMS} moves per request"
        )));
    }
    let library = format!("{}/", args.media_root.trim_end_matches('/'));
    let (mut moved, mut forgotten) = (0, 0);
    for change in &args.moves {
        check_target(&change.to, &library)?;
        if run(tx, MOVE, [&change.to, &change.from, &args.media_root])? == 0 {
            continue;
        }
        moved += 1;
        forget_local_pictures(tx, change, &library)?;
        if change.forget_scraped {
            forgotten += forget_scraped(tx, &change.to)?;
        }
    }
    let mut outcome = Outcome::new(json!({ "moved": moved }), moved);
    outcome.audit = Some(Audit {
        message: "scan.move_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.moves.len())),
            ("moved", json!(moved)),
            ("forgotten", json!(forgotten)),
        ],
    });
    Ok(outcome)
}

fn check_target(path: &str, library: &str) -> Result<(), StoragedError> {
    let detour = |part: &str| matches!(part, "" | "." | "..");
    match path.strip_prefix(library) {
        Some(rest) if !rest.split('/').any(detour) => Ok(()),
        _ => Err(StoragedError::new(
            ErrorCode::ScopeMismatch,
            format!("`{path}` is not inside `{library}`"),
        )),
    }
}

/// Removes the paths of pictures that stayed behind, because an upsert that finds none
/// keeps the stored path. Stills are named after the video, covers belong to its folder.
fn forget_local_pictures(
    tx: &Transaction<'_>,
    change: &MovieMove,
    library: &str,
) -> Result<(), StoragedError> {
    let folder = |path: &str| path.rsplit_once('/').map(|(folder, _)| folder.to_owned());
    let mut columns = vec!["episode_still", "episode_still_local"];
    if folder(&change.from) != folder(&change.to) {
        columns.extend(["cover_local", "fanart_local"]);
    }
    for column in columns {
        let sql =
            format!("UPDATE movies SET {column}=NULL WHERE path=?1 AND instr({column}, ?2)=1");
        run(tx, &sql, [change.to.as_str(), library])?;
    }
    Ok(())
}

/// Removes what `metadata.clear_scraped` removes and what the scan read from the old name,
/// but keeps pictures the user uploaded or picked from the library: those have no address.
fn forget_scraped(tx: &Transaction<'_>, path: &str) -> Result<u64, StoragedError> {
    let sql = format!(
        "UPDATE movies SET {FORGET_SCRAPED}, pending_review=0, review_candidates=NULL, \
         cover_local=CASE WHEN COALESCE(cover_remote, '')='' THEN cover_local END, \
         cover_remote=NULL, \
         fanart_local=CASE WHEN instr(fanart_local, '://')=0 THEN fanart_local END, \
         clean_title=NULL, display_title=NULL, episode_number=NULL WHERE path=?"
    );
    run(tx, &sql, [path])
}
