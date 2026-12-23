using MediaTree.Windows.Models;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Providers.Jellyfin;
using MediaTree.Windows.Services;
using MediaTree.Windows.ViewModels;
using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Diagnostics;
using System.Threading;
using System.Threading.Tasks;
using System.Text.Json;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class ServiceLogicTests
{
    [Fact]
    public void PlaybackProgressUsesNinetyPercentWatchedThreshold()
    {
        var service = new PlaybackProgressService(null!);

        Assert.False(service.ShouldMarkWatched(10, 120));
        Assert.True(service.ShouldMarkWatched(108, 120));
        Assert.True(service.ShouldMarkWatched(60, 30));
    }

    [Fact]
    public void PlayerStateSnapshotCarriesTrackMetadataWithSafeDefaults()
    {
        var snapshot = new PlayerStateSnapshot(1, 2, false);
        var track = new PlayerTrack(3, "audio", "Japanese", "jpn", "aac", true);

        Assert.Empty(snapshot.Tracks);
        Assert.Contains("Japanese", track.DisplayName);
        Assert.Contains("JPN", track.DisplayName);
        Assert.Contains("AAC", track.DisplayName);
        Assert.Contains("外部", track.DisplayName);
    }

    [Fact]
    public void DtoDefaultsMatchWindowsFirstRunExpectations()
    {
        var root = new MediaRootDto();
        var setting = new LibrarySettingDto();
        var movie = new MovieDto { Code = "sample-code" };

        Assert.Equal("auto", root.Scraper);
        Assert.Equal("auto", setting.Scraper);
        Assert.Equal(1, setting.Enabled);
        Assert.Equal("sample-code", movie.BestTitle);
    }

    [Fact]
    public void MovieDtosAcceptWebSpecialAndTmdbCollectionFields()
    {
        var json = """
            {
              "id": 9,
              "path": "Show/sp/interview.mp4",
              "title": "Scraped title",
              "display_title": "Display title",
              "clean_title": "Clean title",
              "folder_levels": "Show/sp",
              "content_role": "special",
              "special_parent_levels": "Show",
              "tmdb_id": "12345",
              "scraper_source": "tmdb_collection",
              "source_id": "998",
              "cover_remote": "/api/media/poster.jpg",
              "cover_local": "covers/poster.jpg"
            }
            """;

        var movie = JsonSerializer.Deserialize<MovieDto>(json);

        Assert.True(movie!.IsSpecial);
        Assert.Equal(12345, movie.TmdbId);
        Assert.Equal("tmdb_collection", movie.ScraperSource);
        Assert.Equal("Show", movie.FolderForSpecials);
        Assert.Equal("interview", movie.BestTitle);
    }

    [Fact]
    public void MovieDtosAcceptWebDetailMetadataFields()
    {
        var json = """
            {
              "id": 12,
              "path": "Show/S01/E01.mkv",
              "episode_overview": "第一集简介",
              "javdb_score": "4.5",
              "javdb_likes": 123,
              "javdb_thumbnails": "[\"https://example.invalid/1.jpg\"]",
              "cast": [
                { "name": "Actor A", "character": "Lead", "person_id": "42" }
              ],
              "crew": [
                { "name": "Director B", "job": "Director", "department": "Directing" }
              ]
            }
            """;

        var movie = JsonSerializer.Deserialize<MovieDto>(json);

        Assert.Equal("第一集简介", movie!.EpisodeOverview);
        Assert.Equal(4.5, movie.JavdbScore);
        Assert.Equal(123, movie.JavdbLikes);
        Assert.Equal("https://example.invalid/1.jpg", Assert.Single(movie.JavdbThumbnails));
        Assert.Equal("Actor A", Assert.Single(movie.Cast).Name);
        Assert.Equal("Lead", movie.Cast[0].Detail);
        Assert.Equal("Director", Assert.Single(movie.Crew).Job);
    }

    [Fact]
    public void MovieDtosAcceptLegacyStaffJsonStringsFromMovieLists()
    {
        var json = """
            {
              "movies": [
                {
                  "id": 12,
                  "path": "Show/S01/E01.mkv",
                  "cast": "[{\"name\":\"Actor A\",\"role\":\"Lead\"}]",
                  "crew": "Director B, Studio C"
                }
              ],
              "total": 1
            }
            """;

        var response = JsonSerializer.Deserialize<MoviesResponseDto>(json);

        var movie = Assert.Single(response!.Movies);
        Assert.Equal("Actor A", Assert.Single(movie.Cast).Name);
        Assert.Equal("Lead", movie.Cast[0].Detail);
        Assert.Equal(["Director B", "Studio C"], movie.Crew.ConvertAll(item => item.Name));
        Assert.All(movie.Crew, item => Assert.Equal("legacy", item.Source));
    }

    [Fact]
    public void FolderSpecialsDtoAcceptsWebResponse()
    {
        var json = """
            {
              "show_specials": true,
              "special_count": 1,
              "movies": [
                { "id": 3, "path": "Show/sp/a.mp4", "content_role": "special" }
              ]
            }
            """;

        var response = JsonSerializer.Deserialize<FolderSpecialsResponseDto>(json);

        Assert.True(response!.ShowSpecials);
        Assert.Equal(1, response.SpecialCount);
        Assert.True(Assert.Single(response.Movies).IsSpecial);
    }

    [Fact]
    public void UpdateDtoIgnoresRemovedSyncFields()
    {
        var json = """
            {
              "current_version": "1.0.12",
              "has_update": true,
              "remote_latest": {
                "version": "1.0.11",
                "published_at": "2026-06-09T00:00:00Z"
              },
              "latest_sync_warning": {
                "type": "remote-latest-outdated",
                "severity": "warning",
                "release_version": "1.0.13",
                "message": "latest 未同步",
                "action": "请同步 latest"
              },
              "versions": []
            }
            """;

        var response = JsonSerializer.Deserialize<UpdateCheckResultDto>(json);

        Assert.Empty(response!.Versions);
    }

    [Fact]
    public void UpdateIndicatorShowsOnlyWhenUpdateExists()
    {
        Assert.False(UpdateIndicatorState.ShouldShow(null));
        Assert.False(UpdateIndicatorState.ShouldShow(new UpdateCheckResultDto { HasUpdate = false }));
        Assert.True(UpdateIndicatorState.ShouldShow(new UpdateCheckResultDto { HasUpdate = true }));
    }

    [Fact]
    public async Task JellyfinCompatibleClientMapsLibrariesFoldersMoviesAndPlaybackUrls()
    {
        using var server = new OneShotJsonServer(
            new OneShotJsonResponse(200, """
                {
                  "Items": [
                    { "Id": "lib-1", "Name": "Movies", "CollectionType": "movies" }
                  ]
                }
                """),
            new OneShotJsonResponse(200, """
                {
                  "Items": [
                    { "Id": "folder-1", "Name": "Shows", "Type": "Folder", "ChildCount": 2 },
                    { "Id": "movie-leaf", "Name": "Standalone Movie", "Type": "Movie", "ChildCount": 0, "RunTimeTicks": 1200000000 }
                  ],
                  "TotalRecordCount": 2
                }
                """),
            new OneShotJsonResponse(200, """
                {
                  "Items": [
                    {
                      "Id": "movie-1",
                      "Name": "Episode One",
                      "OriginalTitle": "Episode One Original",
                      "Overview": "Pilot",
                      "Type": "Episode",
                      "SeriesName": "Sample Show",
                      "SeasonName": "Season 1",
                      "IndexNumber": 1,
                      "ParentIndexNumber": 1,
                      "RunTimeTicks": 600000000,
                      "DateCreated": "2026-06-10T10:00:00Z",
                      "PremiereDate": "2026-06-09T00:00:00Z",
                      "UserData": { "PlaybackPositionTicks": 300000000, "PlayedPercentage": 50, "IsFavorite": true, "Played": true }
                    }
                  ],
                  "TotalRecordCount": 1
                }
                """),
            new OneShotJsonResponse(200, """
                {
                  "Id": "movie-1",
                  "Name": "Episode One",
                  "Overview": "Pilot",
                  "Type": "Episode",
                  "SeriesName": "Sample Show",
                  "SeasonName": "Season 1",
                  "IndexNumber": 1,
                  "ParentIndexNumber": 1,
                  "RunTimeTicks": 600000000,
                  "UserData": { "PlaybackPositionTicks": 300000000, "PlayedPercentage": 50, "IsFavorite": true, "Played": true }
                }
                """),
            new OneShotJsonResponse(204, ""),
            new OneShotJsonResponse(200, "image-bytes"));
        using var cache = new TemporaryDirectory();
        using var api = new JellyfinCompatibleApiClient(server.BaseUri, MediaSourceKind.Jellyfin, cache.Path);
        api.SetBearerToken("media-token");
        api.SetUserId("user-id");
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(5));

        var roots = await api.GetMediaRootsAsync(cancellation.Token);
        var folders = await api.GetFoldersAsync("lib-1", cancellation.Token);
        var movies = await api.GetMoviesAsync("lib-1", "folder-1", "", "created_desc", 20, 0, cancellation.Token);
        var detail = await api.GetMovieDetailAsync(movies.Movies[0].Id, cancellation.Token);
        var progress = await api.GetProgressAsync(detail.Id, cancellation.Token);
        await api.SaveProgressAsync(detail.Id, 42, 60, stopped: false, cancellation.Token);
        var coverUrl = await api.BuildCoverUrlAsync(detail.Id, cancellation.Token);
        var streamUrl = await api.BuildStreamUrlAsync(detail.Id, cancellation.Token);
        var playbackSource = await api.BuildPlaybackSourceAsync(detail.Id, cancellation.Token);

        var root = Assert.Single(roots.Items);
        Assert.Equal("lib-1", root.Path);
        Assert.Equal("Movies", root.Label);
        Assert.Equal(2, folders.Tree.Count);
        var folder = Assert.Single(folders.Tree, item => item.Path == "folder-1");
        Assert.Equal("folder-1", folder.Path);
        Assert.Equal("lib-1", folder.MediaRoot);
        var leaf = Assert.Single(folders.Tree, item => item.Path == "movie-leaf");
        Assert.True(leaf.IsLeaf);
        Assert.True(leaf.MovieId > 0);
        Assert.Equal(1, leaf.MovieCount);
        var movie = Assert.Single(movies.Movies);
        Assert.Equal("Episode One", movie.Title);
        Assert.StartsWith("jellyfin-compatible://", movie.Path);
        Assert.Equal("Sample Show/Season 1", movie.FolderLevels);
        Assert.Equal(60, movie.Duration);
        Assert.Equal(30, movie.PlaybackPosition);
        Assert.Contains("favorite", movie.Tags);
        Assert.Contains("watched", movie.Tags);
        Assert.Equal(movie.Id, detail.Id);
        Assert.True(progress.Played);
        Assert.Equal(50, progress.ProgressPercent);
        Assert.StartsWith("file://", coverUrl);
        Assert.DoesNotContain("media-token", coverUrl);
        Assert.Contains("/Videos/movie-1/stream?static=true", streamUrl);
        Assert.DoesNotContain("api_key", streamUrl);
        Assert.Equal(streamUrl, playbackSource.Uri);
        Assert.Equal("media-token", playbackSource.Headers["X-Emby-Token"]);
        Assert.Contains("MediaBrowser ", playbackSource.Headers["X-Emby-Authorization"]);
        Assert.Contains("Token=\"media-token\"", playbackSource.Headers["X-Emby-Authorization"]);
        Assert.Equal(
            [
                "/Users/user-id/Views",
                "/Users/user-id/Items?ParentId=lib-1&IncludeItemTypes=Folder%2CMovie%2CSeries%2CSeason%2CEpisode%2CBoxSet%2CVideo%2CMusicVideo&Recursive=false&Fields=Overview%2CPeople%2CGenres%2CDateCreated%2CPremiereDate%2CRuntimeTicks%2CUserData%2CSeriesName%2CSeasonName%2CIndexNumber%2CParentIndexNumber%2CPath%2CChildCount%2CCollectionType&Limit=200",
                "/Users/user-id/Items?ParentId=folder-1&IncludeItemTypes=Movie%2CEpisode%2CVideo&Recursive=true&SearchTerm=&SortBy=DateCreated&SortOrder=Descending&StartIndex=0&Limit=20&Fields=Overview%2CPeople%2CGenres%2CDateCreated%2CPremiereDate%2CRuntimeTicks%2CUserData%2CSeriesName%2CSeasonName%2CIndexNumber%2CParentIndexNumber%2CPath%2CChildCount%2CCollectionType",
                $"/Users/user-id/Items/movie-1",
                "/Sessions/Playing/Progress?ItemId=movie-1&PositionTicks=420000000&IsPaused=false&EventName=timeupdate",
                "/Items/movie-1/Images/Primary"
            ],
            server.RequestPaths);
        Assert.Equal("media-token", server.RequestHeaders[^1]["X-Emby-Token"]);
        Assert.Contains("Token=\"media-token\"", server.RequestHeaders[^1]["X-Emby-Authorization"]);
    }

    [Fact]
    public async Task JellyfinCompatibleClientUsesEmbyProgressPathAndMediaBrowserWatchedPaths()
    {
        using var server = new OneShotJsonServer(
            new OneShotJsonResponse(200, """
                {
                  "Items": [
                    {
                      "Id": "movie-1",
                      "Name": "Movie One",
                      "Type": "Movie",
                      "RunTimeTicks": 600000000,
                      "UserData": { "PlaybackPositionTicks": 0, "PlayedPercentage": 0, "Played": false }
                    }
                  ],
                  "TotalRecordCount": 1
                }
                """),
            new OneShotJsonResponse(204, ""),
            new OneShotJsonResponse(204, ""),
            new OneShotJsonResponse(204, ""));
        using var api = new JellyfinCompatibleApiClient(server.BaseUri, MediaSourceKind.Emby);
        api.SetBearerToken("media-token");
        api.SetUserId("user-id");
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(5));

        var movies = await api.GetMoviesAsync("lib-1", "", "", "created_desc", 20, 0, cancellation.Token);
        var movie = Assert.Single(movies.Movies);
        await api.SaveProgressAsync(movie.Id, 42, 60, stopped: false, cancellation.Token);
        await api.AddTagAsync(movie.Id, "watched", cancellation.Token);
        await api.RemoveTagAsync(movie.Id, "watched", cancellation.Token);

        Assert.Equal(
            [
                "/Users/user-id/Items?ParentId=lib-1&IncludeItemTypes=Movie%2CEpisode%2CVideo&Recursive=true&SearchTerm=&SortBy=DateCreated&SortOrder=Descending&StartIndex=0&Limit=20&Fields=Overview%2CPeople%2CGenres%2CDateCreated%2CPremiereDate%2CRuntimeTicks%2CUserData%2CSeriesName%2CSeasonName%2CIndexNumber%2CParentIndexNumber%2CPath%2CChildCount%2CCollectionType",
                "/Users/user-id/PlayingItems/movie-1/Progress?PositionTicks=420000000",
                "/Users/user-id/PlayedItems/movie-1",
                "/Users/user-id/PlayedItems/movie-1"
            ],
            server.RequestPaths);
        Assert.All(server.RequestHeaders, headers =>
        {
            Assert.Equal("media-token", headers["X-Emby-Token"]);
            Assert.StartsWith("Emby ", headers["Authorization"]);
            Assert.Contains("Token=\"media-token\"", headers["Authorization"]);
        });
    }

    [Fact]
    public async Task JellyfinCompatibleClientUsesDistinctReadPathsForRecentFavoritesAndSearch()
    {
        using var server = new OneShotJsonServer(
            new OneShotJsonResponse(200, """{"Items":[],"TotalRecordCount":0}"""),
            new OneShotJsonResponse(200, """{"Items":[],"TotalRecordCount":0}"""),
            new OneShotJsonResponse(200, """{"Items":[],"TotalRecordCount":0}"""));
        using var api = new JellyfinCompatibleApiClient(server.BaseUri, MediaSourceKind.Emby);
        api.SetBearerToken("media-token");
        api.SetUserId("user-id");
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(5));

        await api.GetRecentWatchedAsync("lib-1", 10, 0, cancellation.Token);
        await api.GetFavoritesAsync("lib-1", "name", 10, 0, cancellation.Token);
        await api.GetMoviesAsync("lib-1", "", "matrix", "release_date_desc", 10, 0, cancellation.Token);

        Assert.Contains("SortBy=DatePlayed", server.RequestPaths[0]);
        Assert.Contains("Filters=IsResumable", server.RequestPaths[0]);
        Assert.DoesNotContain("IsPlayed=true", server.RequestPaths[0]);
        Assert.Contains("Filters=IsFavorite", server.RequestPaths[1]);
        Assert.Contains("SortBy=SortName", server.RequestPaths[1]);
        Assert.Contains("SearchTerm=matrix", server.RequestPaths[2]);
        Assert.Contains("SortBy=PremiereDate", server.RequestPaths[2]);
    }

    [Fact]
    public async Task JellyfinCompatibleClientCachesMediaRootsForStartupReuse()
    {
        using var server = new OneShotJsonServer(new OneShotJsonResponse(200, """
            {
              "Items": [
                { "Id": "lib-1", "Name": "Movies", "CollectionType": "movies" }
              ]
            }
            """));
        using var api = new JellyfinCompatibleApiClient(server.BaseUri, MediaSourceKind.Jellyfin);
        api.SetBearerToken("media-token");
        api.SetUserId("user-id");
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(5));

        var setup = await api.GetSetupStatusAsync(cancellation.Token);
        var roots = await api.GetMediaRootsAsync(cancellation.Token);

        Assert.False(setup.NeedsSetup);
        Assert.Equal(["lib-1"], setup.Roots);
        Assert.Equal("Movies", Assert.Single(roots.Items).Label);
        Assert.Equal(["/Users/user-id/Views"], server.RequestPaths);
    }

    [Fact]
    public async Task JellyfinCompatibleClientRejectsMediaTreeLibraryManagementWrites()
    {
        using var api = new JellyfinCompatibleApiClient(new Uri("https://jellyfin.example.invalid/"), MediaSourceKind.Jellyfin);
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(5));

        await Assert.ThrowsAsync<NotSupportedException>(() => api.SaveLibrarySettingAsync(new LibrarySettingDto { MediaRoot = "lib-1" }, cancellation.Token));
        await Assert.ThrowsAsync<NotSupportedException>(() => api.SetLibraryPasswordAsync("lib-1", "secret", cancellation.Token));
        await Assert.ThrowsAsync<NotSupportedException>(() => api.ScanAsync("lib-1", cancellation.Token));
        await Assert.ThrowsAsync<NotSupportedException>(() => api.ClearLibraryAsync("lib-1", cancellation.Token));
        await Assert.ThrowsAsync<NotSupportedException>(() => api.SaveSetupAsync([], "", cancellation.Token));
        await Assert.ThrowsAsync<NotSupportedException>(() => api.SaveUpdateCheckAsync(true, 24, cancellation.Token));
    }

    [Fact]
    public async Task ConcurrentMediaItemLoaderPreservesOrderWhileLimitingConcurrency()
    {
        var inFlight = 0;
        var maxInFlight = 0;
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(5));

        var stopwatch = Stopwatch.StartNew();
        var results = await ConcurrentMediaItemLoader.MapAsync(
            Enumerable.Range(1, 6).ToList(),
            maxConcurrency: 3,
            async (value, token) =>
            {
                var current = Interlocked.Increment(ref inFlight);
                maxInFlight = Math.Max(maxInFlight, current);
                await Task.Delay(120, token);
                Interlocked.Decrement(ref inFlight);
                return value * 10;
            },
            cancellation.Token);
        stopwatch.Stop();

        Assert.Equal([10, 20, 30, 40, 50, 60], results);
        Assert.InRange(maxInFlight, 2, 3);
        Assert.True(stopwatch.Elapsed < TimeSpan.FromMilliseconds(500), $"Expected concurrent loading, took {stopwatch.Elapsed}.");
    }

    [Fact]
    public void BrowsePresenterUsesOnlyCurrentMediaRootPaths()
    {
        var roots = new[]
        {
            new MediaRootDto { Path = @"D:\Movies", Label = "Movies" },
            new MediaRootDto { Path = @"D:\Movies\", Label = "Duplicate" },
            new MediaRootDto { Path = "" },
        };

        var paths = BrowseLibraryPresenter.ActiveMediaRootPaths(roots);

        Assert.Equal([@"D:\Movies"], paths);
    }

    [Fact]
    public void BrowsePresenterMergesMoviesFromActiveRootsWithGlobalLimit()
    {
        var first = new MoviesResponseDto
        {
            Total = 2,
            Movies =
            [
                new MovieDto { Id = 1, CreatedAt = "2026-06-10T10:00:00", MediaRoot = @"D:\Movies" },
                new MovieDto { Id = 2, CreatedAt = "2026-06-08T10:00:00", MediaRoot = @"D:\Movies" },
            ],
        };
        var second = new MoviesResponseDto
        {
            Total = 1,
            Movies =
            [
                new MovieDto { Id = 3, CreatedAt = "2026-06-11T10:00:00", MediaRoot = @"E:\Series" },
            ],
        };

        var merged = BrowseLibraryPresenter.MergeMovieResponses([first, second], "created_desc", 2);

        Assert.Equal(3, merged.Total);
        Assert.Equal([3, 1], merged.Movies.Select(movie => movie.Id).ToList());
    }

    [Fact]
    public void BrowsePresenterMergesMoviesFromActiveRootsWithGlobalPagination()
    {
        var first = new MoviesResponseDto
        {
            Total = 3,
            Movies =
            [
                new MovieDto { Id = 1, CreatedAt = "2026-06-10T10:00:00", MediaRoot = @"D:\Movies" },
                new MovieDto { Id = 2, CreatedAt = "2026-06-08T10:00:00", MediaRoot = @"D:\Movies" },
                new MovieDto { Id = 5, CreatedAt = "2026-06-06T10:00:00", MediaRoot = @"D:\Movies" },
            ],
        };
        var second = new MoviesResponseDto
        {
            Total = 2,
            Movies =
            [
                new MovieDto { Id = 3, CreatedAt = "2026-06-11T10:00:00", MediaRoot = @"E:\Series" },
                new MovieDto { Id = 4, CreatedAt = "2026-06-09T10:00:00", MediaRoot = @"E:\Series" },
            ],
        };

        var merged = BrowseLibraryPresenter.MergeMovieResponses([first, second], "created_desc", limit: 2, offset: 2);

        Assert.Equal(5, merged.Total);
        Assert.Equal([4, 2], merged.Movies.Select(movie => movie.Id).ToList());
    }

    [Fact]
    public void BrowsePresenterFiltersExcludedFoldersAndDescendantMovies()
    {
        var folders = new[]
        {
            new FolderNodeDto { Path = "Series", MovieCount = 2 },
            new FolderNodeDto { Path = "Other", MovieCount = 1 },
        };
        var movies = new MoviesResponseDto
        {
            Movies =
            [
                new MovieDto { Id = 1, FolderLevels = "Series" },
                new MovieDto { Id = 2, FolderLevels = "Series/Season 1" },
                new MovieDto { Id = 3, FolderLevels = "Other" },
            ],
            Total = 3,
        };
        var excluded = new HashSet<string> { "Series" };

        var visibleFolders = BrowseLibraryPresenter.FilterExcludedFolders(folders, excluded);
        var visibleMovies = BrowseLibraryPresenter.FilterExcludedMovies(movies, excluded);

        Assert.Equal(["Other"], visibleFolders.Select(folder => folder.Path).ToList());
        Assert.Equal([3], visibleMovies.Movies.Select(movie => movie.Id).ToList());
        Assert.Equal(1, visibleMovies.Total);
    }

    [Fact]
    public void BrowsePresenterCanPreservePagedTotalWhenFilteringExcludedMovies()
    {
        var movies = new MoviesResponseDto
        {
            Movies =
            [
                new MovieDto { Id = 1, FolderLevels = "Series" },
                new MovieDto { Id = 2, FolderLevels = "Other" },
            ],
            Total = 250,
        };

        var visibleMovies = BrowseLibraryPresenter.FilterExcludedMovies(movies, ["Series"], preserveTotal: true);

        Assert.Equal([2], visibleMovies.Movies.Select(movie => movie.Id).ToList());
        Assert.Equal(250, visibleMovies.Total);
    }

    [Fact]
    public void BrowsePresenterPreservesMovieTotalWhenNoFoldersAreExcluded()
    {
        var movies = new MoviesResponseDto
        {
            Movies =
            [
                new MovieDto { Id = 1, FolderLevels = "Series" },
                new MovieDto { Id = 2, FolderLevels = "Other" },
            ],
            Total = 250,
        };

        var visibleMovies = BrowseLibraryPresenter.FilterExcludedMovies(movies, []);

        Assert.Equal([1, 2], visibleMovies.Movies.Select(movie => movie.Id).ToList());
        Assert.Equal(250, visibleMovies.Total);
    }

    [Fact]
    public void ScrapeResultPresenterBuildsCompactDisplayState()
    {
        var result = new ScrapeSearchResultDto
        {
            Source = "tmdb",
            SourceId = "movie/12:34",
            MediaType = "movie",
            Year = "2026",
            OriginalTitle = "",
            PosterUrl = "/api/poster.jpg",
        };

        Assert.Equal("movie/12:34", ScrapeResultPresenter.DisplayTitle(result));
        Assert.Equal(new[] { "tmdb", "movie", "2026" }, ScrapeResultPresenter.MetadataParts(result));
        Assert.True(ScrapeResultPresenter.HasPoster(result));
        Assert.Equal("movie_12_34", ScrapeResultPresenter.SanitizeAutomationId(result.SourceId));
    }

    [Fact]
    public void ScrapeResultPresenterKeepsReturnedScraperOrAppliesFallback()
    {
        var missingScraper = new ScrapeSearchResultDto { Scraper = "" };
        var explicitScraper = new ScrapeSearchResultDto { Scraper = "tmdb_tv" };

        Assert.Equal("auto", ScrapeResultPresenter.NormalizeScraper(missingScraper, "auto").Scraper);
        Assert.Equal("tmdb_tv", ScrapeResultPresenter.NormalizeScraper(explicitScraper, "auto").Scraper);
    }

    [Fact]
    public void ScrapeSearchDtoAcceptsTmdbCollectionCandidates()
    {
        var json = """
            {
              "results": [
                {
                  "source": "tmdb_collection",
                  "source_id": "998",
                  "media_type": "collection",
                  "title": "Sample Collection",
                  "year": "2026",
                  "scraper": "tmdb_collection"
                }
              ]
            }
            """;

        var response = JsonSerializer.Deserialize<SearchScrapeResponseDto>(json);

        var result = Assert.Single(response!.Results);
        Assert.Equal("tmdb_collection", result.Source);
        Assert.Equal("collection", result.MediaType);
        Assert.Equal("tmdb_collection", result.Scraper);
    }

    [Fact]
    public void ContextMenuDtosAcceptWebCoverAndActionResponses()
    {
        var coversJson = """
            {
              "covers": [
                {
                  "url": "https://image.tmdb.org/t/p/w500/sample.jpg",
                  "source": "tmdb_poster",
                  "width": 500,
                  "height": 750,
                  "language": "zh",
                  "vote_count": 8
                }
              ]
            }
            """;
        var actionJson = """{"ok": true, "title": "Sample", "affected": 2, "deleted": 1}""";

        var covers = JsonSerializer.Deserialize<AlternativeCoversResponseDto>(coversJson);
        var action = JsonSerializer.Deserialize<BasicActionResultDto>(actionJson);

        var cover = Assert.Single(covers!.Covers);
        Assert.Equal("tmdb_poster", cover.Source);
        Assert.Equal(500, cover.Width);
        Assert.True(action!.Ok);
        Assert.Equal(2, action.Affected);
        Assert.Equal(1, action.Deleted);
    }

    [Fact]
    public void MovieDtosTreatNullNumericFieldsAsZero()
    {
        var json = """
            {
              "movies": [
                {
                  "id": 7,
                  "path": "sample.mp4",
                  "duration": null,
                  "playback_position": null,
                  "progress_percent": null
                }
              ],
              "total": 1
            }
            """;

        var response = JsonSerializer.Deserialize<MoviesResponseDto>(json);

        var movie = Assert.Single(response!.Movies);
        Assert.Equal(0, movie.Duration);
        Assert.Equal(0, movie.PlaybackPosition);
        Assert.Equal(0, movie.ProgressPercent);
    }

    [Fact]
    public void MovieCardItemPublishesCoverUrlChangesAfterInitialRender()
    {
        var item = new MovieCardItem(new MovieDto { Id = 42, Code = "sample" }, "");
        var changed = new List<string>();
        item.PropertyChanged += (_, args) =>
        {
            if (args.PropertyName is not null)
            {
                changed.Add(args.PropertyName);
            }
        };

        item.CoverUrl = "https://example.invalid/cover.jpg";
        item.FallbackCoverUrl = "https://example.invalid/fallback.jpg";

        Assert.Equal("https://example.invalid/cover.jpg", item.CoverUrl);
        Assert.Equal("https://example.invalid/fallback.jpg", item.FallbackCoverUrl);
        Assert.Contains(nameof(MovieCardItem.CoverUrl), changed);
        Assert.Contains(nameof(MovieCardItem.FallbackCoverUrl), changed);
    }

    [Fact]
    public void FolderDtosTreatNullNumericProgressAsZero()
    {
        var json = """
            {
              "tree": [
                {
                  "name": "S01",
                  "path": "Show/S01",
                  "movie_count": 12,
                  "progress_percent": null,
                  "children": []
                }
              ]
            }
            """;

        var response = JsonSerializer.Deserialize<FoldersResponseDto>(json);

        var folder = Assert.Single(response!.Tree);
        Assert.Equal(0, folder.ProgressPercent);
        Assert.Equal("S01", folder.BestTitle);
    }

    [Fact]
    public void FolderCardItemUsesVideoCountForEpisodeSubtitle()
    {
        var folder = new FolderNodeDto
        {
            Name = "Season 1",
            Path = "Series/Season 1",
            MovieCount = 1,
            VideoCount = 12,
        };

        var item = new FolderCardItem(folder, "");

        Assert.Equal(12, item.DisplayVideoCount);
        Assert.Equal("集", item.DisplayCountUnit);
        Assert.Equal("12 集", item.Subtitle);
    }

    [Fact]
    public void BrowseFolderTreePresenterIncludesEmptyParentFolders()
    {
        var tree = new[]
        {
            new FolderNodeDto
            {
                Name = "Series",
                Path = "Series",
                MovieCount = 0,
                Children =
                [
                    new FolderNodeDto
                    {
                        Name = "Season 1",
                        Path = "Series/Season 1",
                        MovieCount = 12,
                    },
                    new FolderNodeDto
                    {
                        Name = "Extras",
                        Path = "Series/Extras",
                        MovieCount = 0,
                    },
                ],
            },
        };

        var items = BrowseFolderTreePresenter.FlattenAll(tree);

        Assert.Collection(
            items,
            item =>
            {
                Assert.Equal("Series", item.Folder.Path);
                Assert.Equal(0, item.Depth);
            },
            item =>
            {
                Assert.Equal("Series/Season 1", item.Folder.Path);
                Assert.Equal(1, item.Depth);
            },
            item =>
            {
                Assert.Equal("Series/Extras", item.Folder.Path);
                Assert.Equal(1, item.Depth);
            });
    }

    [Fact]
    public void BrowseFolderTreePresenterAssignsFallbackMediaRoot()
    {
        var tree = new[]
        {
            new FolderNodeDto
            {
                Name = "Series",
                Path = "Series",
                Children =
                [
                    new FolderNodeDto
                    {
                        Name = "Season 1",
                        Path = "Series/Season 1",
                    },
                ],
            },
        };

        var items = BrowseFolderTreePresenter.FlattenForMediaRoot(@"D:\Movies", tree);

        Assert.All(items, item => Assert.Equal(@"D:\Movies", item.Folder.MediaRoot));
    }

    [Fact]
    public void BrowseFolderTreePresenterBuildsWebLikeNodeState()
    {
        var folder = new FolderNodeDto { Name = "Season 1", Path = "Series/Season 1", MediaRoot = @"D:\Movies" };
        var item = new BrowseFolderTreeItem(folder, 2);
        var excluded = new HashSet<string> { "Series/Season 1" };
        var expanded = new HashSet<string>();
        var collapsed = new HashSet<string>();

        var collapsedState = BrowseFolderTreePresenter.CreateNodeState(item, excluded, expanded, collapsed);
        BrowseFolderTreePresenter.ToggleExpanded(expanded, collapsed, folder, item.Depth);
        var expandedState = BrowseFolderTreePresenter.CreateNodeState(item, excluded, expanded, collapsed);
        BrowseFolderTreePresenter.ToggleIncluded(excluded, folder.Path);
        var includedState = BrowseFolderTreePresenter.CreateNodeState(item, excluded, expanded, collapsed);
        BrowseFolderTreePresenter.SetIncluded(excluded, folder.Path, false);
        var excludedAgainState = BrowseFolderTreePresenter.CreateNodeState(item, excluded, expanded, collapsed);

        Assert.False(collapsedState.IsExpanded);
        Assert.False(collapsedState.IsIncluded);
        Assert.True(expandedState.IsExpanded);
        Assert.True(includedState.IsIncluded);
        Assert.False(excludedAgainState.IsIncluded);
    }

    [Fact]
    public void BrowseFolderTreePresenterCanCollapseDefaultExpandedNodes()
    {
        var folder = new FolderNodeDto
        {
            Name = "Series",
            Path = "Series",
            MediaRoot = @"D:\Movies",
            Children =
            [
                new FolderNodeDto { Name = "Season 1", Path = "Series/Season 1", MediaRoot = @"D:\Movies" },
            ],
        };
        var item = new BrowseFolderTreeItem(folder, 0);
        var expanded = new HashSet<string>();
        var collapsed = new HashSet<string>();

        var initialState = BrowseFolderTreePresenter.CreateNodeState(item, new HashSet<string>(), expanded, collapsed);
        var initialVisible = BrowseFolderTreePresenter.VisibleNodeStatesForMediaRoot(@"D:\Movies", [folder], new HashSet<string>(), expanded, collapsed);
        BrowseFolderTreePresenter.ToggleExpanded(expanded, collapsed, folder, item.Depth);
        var toggledState = BrowseFolderTreePresenter.CreateNodeState(item, new HashSet<string>(), expanded, collapsed);
        var toggledVisible = BrowseFolderTreePresenter.VisibleNodeStatesForMediaRoot(@"D:\Movies", [folder], new HashSet<string>(), expanded, collapsed);

        Assert.True(initialState.IsExpanded);
        Assert.Equal(["Series", "Series/Season 1"], initialVisible.Select(state => state.Folder.Path).ToList());
        Assert.False(toggledState.IsExpanded);
        Assert.Equal(["Series"], toggledVisible.Select(state => state.Folder.Path).ToList());
    }

    [Fact]
    public void UiPreferencesRoundTripWithWebCompatibleJsonNames()
    {
        var path = Path.Combine(Path.GetTempPath(), $"mediatree-ui-prefs-{Guid.NewGuid():N}.json");
        try
        {
            UiPreferenceStore.Save(new UiPreferenceState
            {
                HideHomeTitleText = true,
                ShowSourceName = true,
                ExcludedFolders = ["Series/Season 1"],
            }, path);

            var json = File.ReadAllText(path);
            Assert.Contains("hideHomeTitleText", json);
            Assert.Contains("showSourceName", json);
            Assert.Contains("excludedFolders", json);

            var preferences = UiPreferenceStore.Load(path);
            Assert.True(preferences.HideHomeTitleText);
            Assert.True(preferences.ShowSourceName);
            Assert.Equal(["Series/Season 1"], preferences.ExcludedFolders);
        }
        finally
        {
            if (File.Exists(path))
            {
                File.Delete(path);
            }
        }
    }
}

file sealed class OneShotJsonServer : IDisposable
{
    private readonly System.Net.Sockets.TcpListener _listener;
    private readonly Task _task;

    public OneShotJsonServer(string responseJson)
        : this(new OneShotJsonResponse(200, responseJson))
    {
    }

    public OneShotJsonServer(params OneShotJsonResponse[] responses)
    {
        _listener = new System.Net.Sockets.TcpListener(IPAddress.Loopback, 0);
        _listener.Start();
        var port = ((IPEndPoint)_listener.LocalEndpoint).Port;
        BaseUri = new Uri($"http://127.0.0.1:{port}/");
        _task = Task.Run(async () =>
        {
            foreach (var response in responses)
            {
                using var client = await _listener.AcceptTcpClientAsync();
                await using var stream = client.GetStream();
                using var reader = new StreamReader(stream, leaveOpen: true);
                var requestLine = await reader.ReadLineAsync();
                RequestPaths.Add(requestLine?.Split(' ', StringSplitOptions.RemoveEmptyEntries).ElementAtOrDefault(1) ?? "");
                var contentLength = 0;
                var requestHeaders = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                string? header;
                while (!string.IsNullOrEmpty(header = await reader.ReadLineAsync()))
                {
                    var separator = header.IndexOf(':', StringComparison.Ordinal);
                    if (separator > 0)
                    {
                        requestHeaders[header[..separator]] = header[(separator + 1)..].Trim();
                    }

                    if (header.StartsWith("Content-Length:", StringComparison.OrdinalIgnoreCase)
                        && int.TryParse(header["Content-Length:".Length..].Trim(), out var parsedLength))
                    {
                        contentLength = parsedLength;
                    }
                }
                RequestHeaders.Add(requestHeaders);

                if (contentLength > 0)
                {
                    var body = new char[contentLength];
                    var read = 0;
                    while (read < contentLength)
                    {
                        var count = await reader.ReadAsync(body, read, contentLength - read);
                        if (count == 0)
                        {
                            break;
                        }

                        read += count;
                    }

                    RequestBodies.Add(new string(body, 0, read));
                }
                else
                {
                    RequestBodies.Add("");
                }

                var responseBytes = System.Text.Encoding.UTF8.GetBytes(response.Json);
                using var writer = new StreamWriter(stream, leaveOpen: true);
                await writer.WriteAsync(
                    $"HTTP/1.1 {response.StatusCode} OK\r\nContent-Type: application/json\r\nContent-Length: {responseBytes.Length}\r\nConnection: close\r\n\r\n");
                await writer.FlushAsync();
                await stream.WriteAsync(responseBytes);
            }
        });
    }

    public Uri BaseUri { get; }

    public List<string> RequestPaths { get; } = [];

    public List<string> RequestBodies { get; } = [];

    public List<Dictionary<string, string>> RequestHeaders { get; } = [];

    public string RequestPath => RequestPaths.FirstOrDefault() ?? "";

    public void Dispose()
    {
        _listener.Stop();
        try
        {
            _task.Wait(TimeSpan.FromSeconds(1));
        }
        catch
        {
        }
    }
}

file sealed record OneShotJsonResponse(int StatusCode, string Json);
