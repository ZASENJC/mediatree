using System.Net;
using System.Net.Http.Headers;
using MediaTree.Windows.Models;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using Xunit;
using Xunit.Abstractions;

namespace MediaTree.Windows.Tests;

/// <summary>
/// Drives the client against a real, brand-new MediaTree server. Skipped unless MEDIATREE_TEST_SERVER holds its address.
/// The server needs /media/movies and /media/anime with a few videos, one of them "Arrival (2016)" with a .srt beside it.
/// Everything on that server is changed, so never point this at one that is in use.
/// </summary>
public sealed class LiveServerTests(ITestOutputHelper output)
{
    private const string Username = "admin";
    private const string Password = "a-test-password";
    private static readonly string? Address = Environment.GetEnvironmentVariable("MEDIATREE_TEST_SERVER");

    private sealed class LiveFactAttribute : FactAttribute
    {
        public LiveFactAttribute()
        {
            if (string.IsNullOrWhiteSpace(Address))
            {
                Skip = "Set MEDIATREE_TEST_SERVER to a throwaway server to run this.";
            }
        }
    }

    [LiveFact]
    public async Task EverythingTheAppUsesWorks()
    {
        var endpoint = await ConnectForTheFirstTimeAsync();
        using var api = new MediaTreeApiClient(endpoint);
        var expired = 0;
        api.SessionExpired += (_, _) => expired++;
        api.UseAccount(new MediaSourceCredentials(Username, Password));
        var services = MediaProviderFactory.CreateMediaTreeServices(api);

        await SetUpLibrariesAsync(services.Library);
        var movie = await BrowseAsync(services, api);
        await PlayAsync(services, api, movie);
        await OrganizeAsync(services, movie);
        await MaintainAsync(services, api);
        Assert.Equal(0, expired);

        await ChangeThePasswordAsync(endpoint);
    }

    private async Task<Uri> ConnectForTheFirstTimeAsync()
    {
        using var tester = new ServerConnectionTester();
        var fresh = await tester.TestAsync(MediaSourceKind.RemoteMediaTree, Address!, "", "");
        output.WriteLine($"{fresh.Outcome}: {fresh.Message}");
        Assert.Equal(ConnectionOutcome.NeedsAdmin, fresh.Outcome);
        Assert.Contains("8", (await tester.CreateAdminAsync(fresh.Endpoint!, Username, "short")).Message);
        Assert.True((await tester.CreateAdminAsync(fresh.Endpoint!, Username, Password)).Succeeded);
        Assert.Equal(ConnectionOutcome.WrongPassword, (await tester.CreateAdminAsync(fresh.Endpoint!, Username, Password)).Outcome);
        Assert.Equal(ConnectionOutcome.WrongPassword, (await tester.TestAsync(MediaSourceKind.RemoteMediaTree, Address!, Username, "wrong-password")).Outcome);
        var connected = await tester.TestAsync(MediaSourceKind.RemoteMediaTree, Address!, Username, Password);
        output.WriteLine($"{connected.Outcome}: {connected.Message}");
        Assert.True(connected.Succeeded);
        return connected.Endpoint!;
    }

    private async Task SetUpLibrariesAsync(LibraryService library)
    {
        // The first call has no session yet, so this also covers signing in by itself.
        var setup = await library.GetSetupStatusAsync();
        Assert.True(setup.NeedsSetup);
        Assert.Equal(["/media/anime", "/media/movies"], setup.Roots.Order());
        await library.SaveSetupAsync(setup.Roots.Select(root => new LibrarySetupDto { MediaRoot = root, Scraper = "none" }).ToList(), "");
        Assert.False((await library.GetSetupStatusAsync()).NeedsSetup);

        foreach (var root in setup.Roots)
        {
            var started = DateTimeOffset.UtcNow;
            await library.StartScanAsync(root);
            var progress = new ScanProgress(started);
            while (progress.Observe(await library.GetScanStatusAsync(root), DateTimeOffset.UtcNow) == ScanPhase.Running)
            {
                Assert.True(DateTimeOffset.UtcNow - started < TimeSpan.FromSeconds(60), progress.Text);
                await Task.Delay(300);
            }

            output.WriteLine($"scan {root}: {progress.Text}");
            Assert.StartsWith("扫描完成", progress.Text);
        }

        var roots = (await library.GetMediaRootsAsync()).Items;
        Assert.All(roots, root => Assert.Equal(2, root.MovieCount));
        var setting = (await library.GetLibrarySettingsAsync()).Single(item => LibraryService.RootsMatch(item.MediaRoot, "/media/movies"));
        Assert.Equal("none", setting.Scraper);
        await library.SaveLibrarySettingAsync(setting);
        await library.SetLibraryPasswordAsync("/media/anime", "library-pass");
        Assert.True((await library.GetMediaRootsAsync()).Items.Single(root => root.Path == "/media/anime").Locked);
        await library.SetLibraryPasswordAsync("/media/anime", "");
        Assert.NotNull(await library.GetScanLogAsync("/media/movies"));
    }

    private async Task<MovieDto> BrowseAsync(MediaTreeServices services, MediaTreeApiClient api)
    {
        var folders = (await services.Library.GetFoldersAsync("/media/anime")).Tree;
        Assert.Contains(folders, folder => folder.Path.Contains("Show"));
        var list = await services.Movie.GetMoviesAsync("/media/movies", "", "created_desc", 20, 0);
        Assert.Equal(2, list.Total);
        Assert.Single((await services.Movie.GetMoviesAsync("/media/movies", "Arrival", "created_desc", 20, 0)).Movies);
        var movie = list.Movies.Single(item => item.Path.Contains("Arrival"));

        var detail = await services.Movie.GetMovieDetailAsync(movie.Id);
        Assert.Equal(movie.Path, detail.Path);
        Assert.NotEqual("", detail.BestTitle);
        await services.Movie.GetFolderSpecialsAsync(folders[0].Path, "/media/anime", includeMovies: true);
        var missing = await Assert.ThrowsAsync<MediaServerException>(() => services.Movie.GetMovieDetailAsync(987654));
        Assert.Equal(ServerErrorKind.NotFound, missing.Kind);

        // Without scraping there is no artwork; the address only has to be accepted.
        using var http = new HttpClient();
        using var cover = await http.GetAsync(await api.BuildCoverUrlAsync(movie.Id));
        Assert.Contains(cover.StatusCode, new[] { HttpStatusCode.OK, HttpStatusCode.NotFound });
        return movie;
    }

    private async Task PlayAsync(MediaTreeServices services, MediaTreeApiClient api, MovieDto movie)
    {
        using var http = new HttpClient();
        var source = await api.BuildPlaybackSourceAsync(movie.Id);
        using var range = new HttpRequestMessage(HttpMethod.Get, source.Uri);
        range.Headers.Range = new RangeHeaderValue(1000, 1999);
        using var part = await http.SendAsync(range);
        Assert.Equal(HttpStatusCode.PartialContent, part.StatusCode);
        Assert.Equal(1000, (await part.Content.ReadAsByteArrayAsync()).Length);
        using var refused = await http.GetAsync(source.Uri.Split('?')[0]);
        Assert.Equal(HttpStatusCode.Unauthorized, refused.StatusCode);

        var tracks = await api.GetSubtitleTracksAsync(movie.Id);
        output.WriteLine("subtitles: " + string.Join(", ", tracks.Select(track => $"{track.Index}/{track.IsExternal}/{track.Language}/{track.Name}")));
        Assert.Contains(tracks, track => !track.IsExternal);
        var external = Assert.Single(tracks, track => track.IsExternal);
        Assert.Contains("外挂字幕", await http.GetStringAsync(await api.BuildSubtitleUrlAsync(movie.Id, external.Index)));

        // Servers leave the first minute out of "continue watching".
        await services.PlaybackProgress.SaveAsync(movie.Id, 900, 6000, stopped: true);
        Assert.Equal(900, (await services.Movie.GetProgressAsync(movie.Id)).Position);
        Assert.Contains((await services.Movie.GetRecentWatchedAsync("/media/movies", 20, 0)).Movies, item => item.Id == movie.Id);
    }

    private async Task OrganizeAsync(MediaTreeServices services, MovieDto movie)
    {
        await services.Movie.AddTagAsync(movie.Id, "favorite");
        Assert.Contains((await services.Movie.GetFavoritesAsync("/media/movies", "created_desc", 20, 0)).Movies, item => item.Id == movie.Id);
        await services.Movie.RemoveTagAsync(movie.Id, "favorite");
        Assert.Empty((await services.Movie.GetFavoritesAsync("/media/movies", "created_desc", 20, 0)).Movies);

        Assert.True((await services.Movie.EditMovieAsync(movie.Id, "降临", "", "", "2016-11-11", null)).Ok);
        Assert.Equal("降临", (await services.Movie.GetMovieDetailAsync(movie.Id)).Title);
        await services.Movie.SetFolderSpecialsAsync("Show", "/media/anime", showSpecials: true);

        using var directory = new TemporaryDirectory();
        await File.WriteAllBytesAsync(directory.File("cover.png"), Convert.FromBase64String(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="));
        Assert.True((await services.Movie.UploadMovieCoverAsync(movie.Id, directory.File("cover.png"))).Ok);
        var alternatives = await services.Movie.GetAlternativeCoversAsync(movie.Id);
        Assert.NotNull(alternatives);
    }

    private async Task MaintainAsync(MediaTreeServices services, MediaTreeApiClient api)
    {
        var config = await api.GetConfigAsync();
        await api.SaveUpdateCheckAsync(false, config.UpdateCheckIntervalHours);
        Assert.False((await api.GetConfigAsync()).UpdateCheckEnabled);
        await api.SaveTmdbConfigAsync("Bearer not-a-real-token");
        Assert.True((await api.GetConfigAsync()).TmdbConfigured);
        await api.SaveTmdbConfigAsync("");
        Assert.False((await api.GetConfigAsync()).TmdbConfigured);

        var version = await services.Updates.GetVersionAsync();
        Assert.False(AppVersion.IsOlder(version.Version, AppVersion.MinimumServerVersion));
        var updates = await services.Updates.CheckForUpdatesAsync();
        output.WriteLine($"server {version.Version}, update: {updates.HasUpdate}, versions: {updates.Versions.Count}, error: {updates.Error}");
        var status = await services.Updates.GetStatusAsync();
        Assert.False(status.CanRollback);
        await Assert.ThrowsAsync<MediaServerException>(() => services.Updates.RollbackAsync());

        // A session the server no longer knows, for example after its key changed.
        api.SetBearerToken("expired");
        Assert.Equal(2, (await services.Library.GetMediaRootsAsync()).Items.Count);

        using var directory = new TemporaryDirectory();
        foreach (var (type, name) in new[] { ("core", "core.db"), ("full", "full.tar.gz") })
        {
            await api.DownloadBackupAsync(type, directory.File(name));
            var restored = await api.RestoreBackupAsync(directory.File(name));
            Assert.True(restored.Ok);
            output.WriteLine($"{name}: {new FileInfo(directory.File(name)).Length} bytes, {restored.Message}, orphans: {restored.OrphanCount}");
        }

        Assert.Equal(2, (await services.Movie.GetMoviesAsync("/media/movies", "", "created_desc", 20, 0)).Total);
        await services.Library.ClearLibraryAsync("/media/anime");
        Assert.Equal(2, (await services.Movie.GetMoviesAsync("/media/anime", "", "created_desc", 20, 0)).Total);
    }

    private static async Task ChangeThePasswordAsync(Uri endpoint)
    {
        const string changed = "another-password";
        using var api = new MediaTreeApiClient(endpoint);
        api.SetBearerToken((await api.LoginAsync(Username, Password)).Token);
        await api.ChangePasswordAsync(Username, Password, Username, changed);
        await Assert.ThrowsAsync<MediaServerException>(() => api.LoginAsync(Username, Password));
        Assert.NotEqual("", (await api.LoginAsync(Username, changed)).Token);
    }
}
