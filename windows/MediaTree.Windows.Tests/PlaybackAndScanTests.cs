using System.Reflection;
using MediaTree.Windows.Models;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class PlaybackAndScanTests
{
    private static PlaybackMonitor Playing(double position, double duration, double start = 0)
    {
        var monitor = new PlaybackMonitor();
        monitor.Begin(start);
        monitor.Observe(position, duration);
        return monitor;
    }

    [Theory]
    [InlineData(5990, 6000, PlaybackEndReason.EndOfStream, PlaybackEnd.Finished)]
    [InlineData(5900, 6000, PlaybackEndReason.EndOfStream, PlaybackEnd.Finished)]
    [InlineData(3000, 6000, PlaybackEndReason.EndOfStream, PlaybackEnd.Interrupted)]
    [InlineData(5999, 6000, PlaybackEndReason.Error, PlaybackEnd.Interrupted)]
    [InlineData(20, 30, PlaybackEndReason.EndOfStream, PlaybackEnd.Finished)]
    [InlineData(3000, 6000, PlaybackEndReason.Stopped, PlaybackEnd.Ignored)]
    public void ADroppedConnectionIsNotTheEndOfTheFilm(double position, double duration, PlaybackEndReason reason, PlaybackEnd expected)
        => Assert.Equal(expected, Playing(position, duration).End(reason));

    [Fact]
    public void AVideoThatNeverStartedIsAFailure()
    {
        var monitor = new PlaybackMonitor();
        monitor.Begin(1200);
        Assert.Equal(PlaybackEnd.FailedToStart, monitor.End(PlaybackEndReason.Error));
        Assert.False(monitor.CanSave);
        Assert.Equal(1200, monitor.LastPosition);
        Assert.Equal(PlaybackEnd.Ignored, monitor.End(PlaybackEndReason.Error));
    }

    [Fact]
    public void AnIdlePlayerDoesNotEraseTheProgress()
    {
        var monitor = Playing(3000, 6000);
        monitor.End(PlaybackEndReason.Error);
        monitor.Observe(0, 0);
        monitor.Observe(0, 6000);
        monitor.Observe(double.NaN, 6000);
        Assert.Equal(3000, monitor.LastPosition);
        Assert.True(monitor.CanSave);

        monitor.Begin(monitor.LastPosition);
        Assert.False(monitor.CanSave);
        monitor.Observe(3001, 6000);
        Assert.Equal(3001, monitor.LastPosition);
    }

    private static readonly DateTimeOffset Start = new(2026, 12, 1, 8, 0, 0, TimeSpan.Zero);

    private static ScanStatusDto Status(string status, int done = 0, int total = 0) => new() { Status = status, Done = done, Total = total };

    [Fact]
    public void AScanRunsThroughItsPhases()
    {
        var progress = new ScanProgress(Start);
        Assert.Equal(ScanPhase.Running, progress.Observe(Status("not_found"), Start.AddSeconds(1)));
        Assert.Equal(ScanPhase.Running, progress.Observe(Status("scanning"), Start.AddSeconds(2)));
        Assert.Equal(ScanPhase.Running, progress.Observe(Status("scraping", 3, 12), Start.AddMinutes(20)));
        Assert.Contains("3/12", progress.Text);
        Assert.Equal(ScanPhase.Finished, progress.Observe(Status("done", 12, 12), Start.AddMinutes(30)));
    }

    [Fact]
    public void AScanTheServerForgotEnds()
        => Assert.Equal(ScanPhase.Finished, new ScanProgress(Start).Observe(Status("not_found"), Start.AddSeconds(10)));

    [Fact]
    public void AShortOutageDoesNotStopTheProgress()
    {
        var progress = new ScanProgress(Start);
        progress.Observe(Status("scraping", 1, 2), Start.AddSeconds(5));
        var error = new MediaServerException(ServerErrorKind.Timeout, "没有回应。");
        Assert.Equal(ScanPhase.Running, progress.ObserveFailure(error, Start.AddSeconds(60)));
        Assert.Equal(ScanPhase.Running, progress.Observe(Status("scraping", 2, 2), Start.AddSeconds(90)));
        Assert.Equal(ScanPhase.LostContact, progress.ObserveFailure(error, Start.AddSeconds(230)));
        Assert.Contains("没有回应", progress.Text);
    }

    [Fact]
    public void SkippedCleanupIsMentioned()
    {
        var progress = new ScanProgress(Start);
        progress.Observe(new ScanStatusDto { Status = "done", CleanupSkipped = "root unreachable" }, Start.AddMinutes(1));
        Assert.Contains("记录已保留", progress.Text);
    }

    [Fact]
    public void ServerPathsAreCaseSensitive()
    {
        Assert.True(LibraryService.RootsMatch("/media/Movies/", "/media/Movies"));
        Assert.False(LibraryService.RootsMatch("/media/Movies", "/media/movies"));
        Assert.True(LibraryService.RootsMatch("/", "/"));
    }

    private const string Releases = """
        [
          {"tag_name":"1.2.0","html_url":"https://github.com/ZASENJC/mediatree/releases/tag/1.2.0","assets":[{"name":"mediatree-app-1.2.0.tar.gz"}]},
          {"tag_name":"1.1.03","html_url":"https://github.com/ZASENJC/mediatree/releases/tag/1.1.03","assets":[{"name":"MediaTree-Windows-1.1.03-portable.zip"}]},
          {"tag_name":"1.3.0","html_url":"https://github.com/ZASENJC/mediatree/releases/tag/1.3.0","prerelease":true,"assets":[{"name":"MediaTree-Windows-1.3.0.msix"}]}
        ]
        """;

    [Theory]
    [InlineData("1.1.02", true)]
    [InlineData("1.1.03", false)]
    [InlineData("开发版", false)]
    public async Task OnlyReleasesWithWindowsFilesCount(string current, bool hasUpdate)
    {
        using var server = new FakeServer(_ => FakeResponse.Json(Releases));
        using var service = new ClientUpdateService(server.BaseUri);
        var update = await service.CheckAsync(current);
        Assert.Equal("1.1.03", update.LatestVersion);
        Assert.Equal(hasUpdate, update.HasUpdate);
        Assert.EndsWith("/1.1.03", update.PageUrl);
    }

    [Fact]
    public async Task ADownloadPageOutsideTheProjectIsNotOpened()
    {
        using var server = new FakeServer(_ => FakeResponse.Json("""[{"tag_name":"9.0.0","html_url":"file:///c:/evil.exe","assets":[{"name":"MediaTree-Windows-9.msix"}]}]"""));
        using var service = new ClientUpdateService(server.BaseUri);
        Assert.Equal(ClientUpdateService.ReleasesPage, (await service.CheckAsync("1.0.0")).PageUrl);
    }

    [Fact]
    public async Task NoReleaseAndNoNetworkAreDifferentAnswers()
    {
        using var server = new FakeServer(_ => FakeResponse.Json("[]"));
        using var service = new ClientUpdateService(server.BaseUri);
        Assert.False((await service.CheckAsync("1.1.02")).HasUpdate);
        using var offline = new ClientUpdateService(new Uri($"http://127.0.0.1:{FakeServer.ClosedPort()}/"));
        await Assert.ThrowsAsync<MediaServerException>(() => offline.CheckAsync("1.1.02"));
    }

    [Fact]
    public void ADeveloperBuildHasNoVersion()
        => Assert.Equal("开发版", ClientUpdateService.CurrentVersion(Assembly.GetExecutingAssembly()));
}
