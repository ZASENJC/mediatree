-- 金标 `recent_watched_matrix` 的数据，与 `tools/golden/catalog_queries.py` 的
-- `_recent_watched_datasets` 相同；行的顺序决定影片 id，不能调整。
WITH added(file, code, title, folder, duration, tmdb_id, season, episode, local) AS (VALUES
  ('RW/fresh.mkv', 'RW-FRESH', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/thirteen.mkv', 'RW-13', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/stale.mkv', 'RW-STALE', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/at-min.mkv', 'RW-MIN', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/played.mkv', 'RW-PLAYED', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/tagged.mkv', 'RW-TAGGED', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/exact.mkv', 'RW-EXACT', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/below.mkv', 'RW-BELOW', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RW/hour.mkv', 'RW-HOUR', NULL, 'RW', 95, NULL, NULL, NULL, NULL),
  ('RW/tag-only.mkv', 'RW-TAGONLY', NULL, '', 1200, NULL, NULL, NULL, NULL),
  ('RWShow/S01/E01.mkv', 'RW-S01E01', 'RW Show', 'RWShow/S01', 1200, 7001, 1, 1, NULL),
  ('RWShow/S01/E02.mkv', 'RW-S01E02', 'RW Show', 'RWShow/S01', 1200, 7001, 1, 2, NULL),
  ('RWShow/S01/E03.mkv', 'RW-S01E03', 'RW Show', 'RWShow/S01', 1200, 7001, 1, 3, NULL),
  ('DoneShow/S01/E01.mkv', 'DONE-S01E01', 'Done Show', 'DoneShow/S01', 1200, 7002, 1, 1, NULL),
  ('DoneShow/S01/E02.mkv', 'DONE-S01E02', 'Done Show', 'DoneShow/S01', 1200, 7002, 1, 2, NULL),
  ('OldShow/S01/E01.mkv', 'OLD-S01E01', 'Old Show', 'OldShow/S01', 1200, 7003, 1, 1, NULL),
  ('OldShow/S01/E02.mkv', 'OLD-S01E02', 'Old Show', 'OldShow/S01', 1200, 7003, 1, 2, NULL),
  ('FolderShow/f1.mkv', 'FOLDER-1', 'Folder Show', 'FolderShow', 1200, NULL, NULL, NULL, 1),
  ('FolderShow/f2.mkv', 'FOLDER-2', 'Folder Show', 'FolderShow', 1200, NULL, NULL, NULL, 2),
  ('PathShow/p1.mkv', 'PATH-1', 'Path Show', '', 1200, NULL, NULL, NULL, 1),
  ('PathShow/p2.mkv', 'PATH-2', 'Path Show', '', 1200, NULL, NULL, NULL, 2),
  ('RW/sp/special.mkv', 'RW-SPECIAL', 'RW Special', 'RW/sp', 1200, NULL, NULL, NULL, NULL)
)
INSERT INTO movies (
  path, code, title, folder_levels, duration, tmdb_id, tmdb_season, tmdb_episode, episode_number,
  tmdb_type, clean_title, display_title, content_role, special_parent_levels,
  media_root, created_at, updated_at, external_audio_tracks, "cast", crew
)
SELECT
  '/media/library/' || file, code, COALESCE(title, code), folder, duration, tmdb_id, season,
  episode, local, IIF(tmdb_id, 'tv', NULL), IIF(COALESCE(episode, local), title, NULL),
  title || ' - EP0' || COALESCE(episode, local), IIF(folder = 'RW/sp', 'special', 'main'),
  IIF(folder = 'RW/sp', 'RW', NULL), '/media/library', '2026-01-01 00:00:00', '<now>', '[]',
  '[]', '[]'
FROM added;

WITH watched(code, seconds, played, days) AS (VALUES
  ('RW-FRESH', 61, 0, 1), ('RW-13', 61, 0, 13), ('RW-STALE', 61, 0, 15), ('RW-MIN', 60, 0, 1),
  ('RW-PLAYED', 61, 1, 1), ('RW-TAGGED', 61, 0, 1), ('RW-EXACT', 1080, 0, 1),
  ('RW-BELOW', 1079, 0, 1), ('RW-HOUR', 5000, 0, 1), ('RW-S01E01', 1100, 1, 1),
  ('DONE-S01E01', 1200, 1, 2), ('DONE-S01E02', 1200, 1, 2), ('OLD-S01E01', 1200, 1, 15),
  ('FOLDER-1', 1200, 1, 1), ('PATH-1', 1200, 1, 1), ('RW-SPECIAL', 120, 0, 1)
)
INSERT INTO user_data (user_id, item_id, playback_position_ticks, played, last_played_date)
SELECT 'web', movies.id, seconds * 10000000, watched.played, datetime('now', '-' || days || ' days')
FROM watched JOIN movies USING (code);

INSERT INTO tags (movie_id, tag, created_at)
SELECT id, 'watched', datetime('now', '-1 day') FROM movies WHERE code IN ('RW-TAGGED', 'RW-TAGONLY');
