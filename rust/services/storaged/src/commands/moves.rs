//! `scan.move_movies` (DIFF-111): Python stored a renamed file as a new movie.

use std::collections::{HashMap, HashSet};

use rusqlite::Transaction;
use serde_json::{json, Value as Json};
use storage_api::args::{MoveMovies, MovieMove};
use storage_api::{StoragedError, MAX_MOVES};

use super::metadata::FORGET_SCRAPED;
use super::scan::check_path;
use super::user_state::{exists, has_chosen_cover, is_in_use};
use super::{invalid, optional, run, Audit, Context, Outcome};

/// `scan.move_movies`. Files may have swapped their names, so every row first gives up its
/// path and then takes the new one.
pub fn move_movies(
    tx: &Transaction<'_>,
    args: &MoveMovies,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    if args.moves.len() > MAX_MOVES {
        return Err(invalid(format!("at most {MAX_MOVES} moves per request")));
    }
    for change in &args.moves {
        check_path(&change.to, &args.media_root)?;
    }
    let plan = plan(tx, args)?;
    for id in &plan.replaced {
        run(tx, "DELETE FROM movies WHERE id=?", [id])?;
    }
    for id in &plan.vacated {
        vacate(tx, *id)?;
    }
    let library = format!("{}/", args.media_root.trim_end_matches('/'));
    let mut forgotten = 0;
    for change in &plan.moves {
        run(
            tx,
            "UPDATE movies SET path=? WHERE id=?",
            rusqlite::params![change.to, change.id],
        )?;
        let forget = change.forget_scraped;
        forgotten += after_rename(tx, &change.from, &change.to, &library, forget)?;
    }
    let moved = plan.moves.len() as u64;
    let mut outcome = Outcome::new(json!({ "moved": moved, "skipped": plan.skipped }), moved);
    outcome.audit = Some(Audit {
        message: "scan.move_movies executed",
        fields: vec![
            ("media_root", json!(args.media_root)),
            ("requested", json!(args.moves.len())),
            ("moved", json!(moved)),
            ("skipped", json!(plan.skipped.len())),
            ("replaced", json!(plan.replaced)),
            ("forgotten", json!(forgotten)),
        ],
    });
    Ok(outcome)
}

/// Takes the path from a row that gets another one or is about to go.
pub(super) fn vacate(tx: &Transaction<'_>, id: i64) -> Result<(), StoragedError> {
    // No library path looks like this.
    let sql = "UPDATE movies SET path='moving:' || id WHERE id=?";
    run(tx, sql, [id]).map(drop)
}

struct Plan<'a> {
    moves: Vec<&'a MovieMove>,
    /// Rows at a target, when only scans have written to them but not to the mover.
    replaced: Vec<i64>,
    /// Movers whose path another one takes.
    vacated: Vec<i64>,
    skipped: Vec<Json>,
}

/// A move that cannot happen leaves its row where it is, which may stop the one that was to
/// take its place.
fn plan<'a>(tx: &Transaction<'_>, args: &'a MoveMovies) -> Result<Plan<'a>, StoragedError> {
    let mut skipped = Vec::new();
    let mut skip = |id: i64, reason: &str| skipped.push(json!({ "id": id, "reason": reason }));
    let mut moves = Vec::new();
    for change in &args.moves {
        let row = "SELECT 1 FROM movies WHERE id=? AND path=? AND media_root=?";
        let row = tx.query_row(
            row,
            rusqlite::params![change.id, change.from, args.media_root],
            |_| Ok(()),
        );
        match optional(row)? {
            Some(()) => moves.push(change),
            // Sent twice, or the database was replaced meanwhile.
            None => skip(change.id, "changed"),
        }
    }
    let mut occupants = Vec::with_capacity(moves.len());
    for change in &moves {
        let occupant: Option<(i64, Option<String>)> = optional(tx.query_row(
            "SELECT id, media_root FROM movies WHERE path=?",
            [&change.to],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ))?;
        occupants.push(occupant);
    }
    let mut movers: HashSet<i64> = moves.iter().map(|change| change.id).collect();
    let followers: HashMap<i64, usize> = occupants
        .iter()
        .enumerate()
        .filter_map(|(index, occupant)| Some((occupant.as_ref()?.0, index)))
        .collect();
    let mut pending: Vec<usize> = (0..moves.len()).collect();
    while let Some(index) = pending.pop() {
        let id = moves[index].id;
        let Some((occupant, library)) = &occupants[index] else {
            continue;
        };
        if movers.contains(occupant) || !movers.contains(&id) {
            continue;
        }
        if library.as_deref() != Some(&args.media_root) {
            skip(id, "taken");
        } else if !is_blank(tx, *occupant)? || is_blank(tx, id)? {
            skip(id, "in_use");
        } else {
            continue;
        }
        movers.remove(&id);
        pending.extend(followers.get(&id));
    }
    let kept = moves.into_iter().zip(occupants);
    let (moves, occupants): (Vec<_>, Vec<_>) = kept
        .filter(|(change, _)| movers.contains(&change.id))
        .unzip();
    let occupants = occupants.into_iter().flatten().map(|(id, _)| id);
    let (vacated, replaced) = occupants.partition(|id| movers.contains(id));
    Ok(Plan {
        moves,
        replaced,
        vacated,
        skipped,
    })
}

/// Whether a row has nothing but what a scan has written. Whatever else it has may be the
/// user's, because edited and scraped values look the same.
pub(super) fn is_blank(tx: &Transaction<'_>, id: i64) -> Result<bool, StoragedError> {
    let own = "original_title, overview, actress, genre, keywords, studios, tagline, status, \
               content_rating, cover_remote, fanart_local, episode_overview";
    let own = own.split(", ").map(|name| format!("{name}!=''"));
    let own = own.collect::<Vec<_>>().join(" OR ");
    let from_nfo = |column: &str, field: &str| {
        format!(
            "{column} IS NOT CASE WHEN json_valid(local_metadata) \
             THEN json_extract(local_metadata, '$.nfo.{field}') END"
        )
    };
    let edited = format!(
        "SELECT EXISTS(SELECT 1 FROM movies WHERE id=? AND ({IS_SCRAPED} OR {own} \
           OR (cover_local!='' AND instr(cover_local, '/')=0) \
           OR (title!='' AND title IS NOT clean_title AND {}) \
           OR (release_date!='' AND {}) OR (duration!=0 AND {})))",
        from_nfo("title", "title"),
        from_nfo("release_date", "premiered"),
        from_nfo("duration", "runtime"),
    );
    Ok(!is_in_use(tx, id)? && !exists(tx, &edited, id)?)
}

/// Clears what no longer fits a row that now has the path `to`, and with `forget` also what
/// was scraped for the old name. Returns how many rows were forgotten.
pub(super) fn after_rename(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    library: &str,
    forget: bool,
) -> Result<u64, StoragedError> {
    // A title from the old name or its NFO goes; the upsert that follows stores the new one.
    run(
        tx,
        "UPDATE movies SET title=NULL WHERE path=?1 AND (scraper_source IS NULL OR ?2) \
         AND (title=clean_title OR title=CASE WHEN json_valid(local_metadata) \
           THEN json_extract(local_metadata, '$.nfo.title') END)",
        rusqlite::params![to, forget],
    )?;
    forget_local_pictures(tx, from, to, library)?;
    if forget {
        forget_scraped(tx, to)
    } else {
        Ok(0)
    }
}

/// Removes the paths of pictures that stayed behind, because an upsert that finds none
/// keeps the stored path. Stills are named after the video, covers belong to its folder.
fn forget_local_pictures(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    library: &str,
) -> Result<(), StoragedError> {
    let folder = |path: &str| path.rsplit_once('/').map(|(folder, _)| folder.to_owned());
    let mut columns = vec!["episode_still", "episode_still_local"];
    if folder(from) != folder(to) {
        columns.extend(["cover_local", "fanart_local"]);
    }
    for column in columns {
        let sql =
            format!("UPDATE movies SET {column}=NULL WHERE path=?1 AND instr({column}, ?2)=1");
        run(tx, &sql, [to, library])?;
    }
    Ok(())
}

/// What a scan reads from the name of a file.
const FORGET_NAME: &str = "clean_title=NULL, display_title=NULL, episode_number=NULL, \
     tmdb_type=NULL, tmdb_season=NULL, tmdb_episode=NULL, episode_title=NULL, \
     pending_review=0, review_candidates=NULL";
pub(super) const IS_SCRAPED: &str = "(tmdb_id IS NOT NULL OR COALESCE(scraper_source, '')<>'' \
     OR COALESCE(source_id, '')<>'' OR COALESCE(bangumi_id, '')<>'' \
     OR COALESCE(javdb_id, '')<>'' OR COALESCE(javdb_url, '')<>'')";

/// Removes what `metadata.clear_scraped` removes and what the scan read from the old name,
/// but keeps pictures the user has chosen.
/// Whatever a movie without a source has was entered by the user, and so was a value that the
/// source has not supplied.
fn forget_scraped(tx: &Transaction<'_>, path: &str) -> Result<u64, StoragedError> {
    let supplied = "SELECT value FROM json_each( \
                    CASE WHEN json_valid(scraper_raw) THEN scraper_raw ELSE '[]' END)";
    // Of two assignments to a column the last one counts.
    let edited = ["title", "actress", "release_date", "duration"].map(|column| {
        format!("{column}=CASE WHEN {column} IN ({supplied}) THEN NULL ELSE {column} END")
    });
    let edited = edited.join(", ");
    let chosen_cover = has_chosen_cover();
    let scraped = format!(
        "UPDATE movies SET {FORGET_SCRAPED}, {edited}, \
         cover_local=CASE WHEN {chosen_cover} THEN cover_local END, \
         cover_remote=CASE WHEN {chosen_cover} THEN cover_remote END, \
         fanart_local=CASE WHEN instr(fanart_local, '://')=0 THEN fanart_local END \
         WHERE path=? AND {IS_SCRAPED}"
    );
    let forgotten = run(tx, &scraped, [path])?;
    run(
        tx,
        &format!("UPDATE movies SET {FORGET_NAME} WHERE path=?"),
        [path],
    )?;
    Ok(forgotten)
}
