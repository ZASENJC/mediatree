//! `metadata.match_episodes` (`tmdb.py:566-640`, `:786`).

use mt_store::sql::folder_descendant_like;
use rusqlite::Transaction;
use storage_api::args::{EpisodeWrite, MatchEpisodes};
use storage_api::StoragedError;

use super::{optional, run, Context, Outcome, SUBTREE};

/// Writes each matched movie, skipping rows that left the folder since they were read.
pub fn match_episodes(
    tx: &Transaction<'_>,
    args: &MatchEpisodes,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let descendants = folder_descendant_like(&args.folder_levels);
    let still_there = format!("SELECT 1 FROM movies WHERE id=? AND {SUBTREE}");
    let mut updated = 0;
    for entry in &args.episodes {
        let found: Option<i64> = optional(tx.query_row(
            &still_there,
            rusqlite::params![
                entry.movie_id,
                args.folder_levels,
                descendants,
                args.media_root
            ],
            |row| row.get(0),
        ))?;
        if found.is_some() {
            write(tx, entry.movie_id, &entry.write)?;
            updated += u64::from(entry.write.core.is_some());
        }
    }
    Ok(Outcome::updated(updated))
}

/// The two episode statements for one movie.
pub(super) fn write(
    tx: &Transaction<'_>,
    movie_id: i64,
    episode: &EpisodeWrite,
) -> Result<(), StoragedError> {
    if let Some(core) = &episode.core {
        run(
            tx,
            "UPDATE movies SET \
             tmdb_id=?, tmdb_type='tv', tmdb_season=?, tmdb_episode=?, \
             episode_title=COALESCE(NULLIF(?, ''), episode_title), \
             episode_overview=COALESCE(NULLIF(?, ''), episode_overview), \
             episode_still=COALESCE(NULLIF(?, ''), episode_still), \
             episode_still_local=COALESCE(NULLIF(?, ''), episode_still_local), \
             updated_at=datetime('now') \
             WHERE id=?",
            rusqlite::params![
                core.tmdb_id,
                core.tmdb_season,
                core.tmdb_episode,
                core.episode_title,
                core.episode_overview,
                core.episode_still,
                core.episode_still_local,
                movie_id,
            ],
        )?;
    }
    if let Some(credits) = &episode.credits {
        run(
            tx,
            "UPDATE movies SET \"cast\"=?, crew=? WHERE id=?",
            rusqlite::params![credits.cast, credits.crew, movie_id],
        )?;
    }
    Ok(())
}
