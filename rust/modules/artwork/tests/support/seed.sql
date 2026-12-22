INSERT INTO library_settings (media_root, scraper, enabled) VALUES
  ('@MEDIA@/Anime', 'auto', 1),
  ('@MEDIA@/Off', 'auto', 0);
INSERT INTO movies (id, path, code, title, folder_levels, media_root, content_role,
                    cover_local, cover_remote, fanart_local, episode_still, episode_still_local,
                    tmdb_type, episode_number, javdb_thumbnails) VALUES
  (1, '@MEDIA@/Anime/Film/film.mkv', 'film', 'Film', 'Film', '@MEDIA@/Anime', 'main',
   '00000000000000aa', 'https://image.tmdb.org/t/p/old.jpg', NULL, NULL, NULL,
   'movie', NULL, '["https://www.javdatabase.com/1.jpg", "https://evil.example/2.jpg"]'),
  (2, '@MEDIA@/Anime/Show/S1/e1.mkv', 'e1', 'E1', 'Show/S1', '@MEDIA@/Anime', 'main',
   '@MEDIA@/Anime/Show/poster.jpg', NULL, NULL, NULL, NULL, 'tv', 1, NULL),
  (3, '@MEDIA@/Anime/Show/S1/sp/extra.mkv', 'extra', 'Extra', 'Show/S1/sp', '@MEDIA@/Anime',
   'special', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
  (4, '@MEDIA@/Anime/Only/sp/bonus.mkv', 'bonus', 'Bonus', 'Only/sp', '@MEDIA@/Anime',
   'special', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
  (5, '@MEDIA@/Anime/S_1/one.mkv', 'one', 'One', 'S_1', '@MEDIA@/Anime', 'main',
   NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
  (6, '@MEDIA@/Anime/SX1/two.mkv', 'two', 'Two', 'SX1', '@MEDIA@/Anime', 'main',
   NULL, 'https://image.tmdb.org/t/p/gone.jpg', NULL, NULL, NULL, NULL, NULL, NULL);
