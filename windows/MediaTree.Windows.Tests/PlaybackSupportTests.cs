using System.Security.Cryptography.X509Certificates;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class PlaybackSupportTests
{
    private static FakeResponse Answer(FakeRequest request, int detailStatus) => request.Path switch
    {
        "/api/media-token" => FakeResponse.Json("""{"token":"media-1","expires_in":21600}"""),
        "/api/subtitle-tracks/7" => FakeResponse.Json("""
            {"tracks":[
              {"index":2,"codec":"subrip","language":"eng","title":"","is_external":false},
              {"index":1000,"codec":"ass","language":"zh","title":"简体","is_external":true},
              {"index":1001,"codec":"srt","language":"","title":"","is_external":true}]}
            """),
        "/api/detail/7" => detailStatus == 200 ? FakeResponse.Json("""{"id":7,"title":"a"}""") : FakeResponse.Detail(detailStatus, "Not Found"),
        _ => FakeResponse.NotFound,
    };

    [Theory]
    [InlineData(0, 0)]
    [InlineData(1, 1)]
    [InlineData(-1, -1)]
    public async Task OnlySubtitleFilesAreHandedToThePlayer(int selected, int expected)
    {
        using var server = new FakeServer(request => Answer(request, 200));
        var subtitles = await PlaybackSupport.GetExternalSubtitlesAsync(new MediaTreeApiClient(server.BaseUri), 7, selected);

        Assert.Equal(["简体", "外挂字幕 2"], subtitles.Select(subtitle => subtitle.Title));
        Assert.Equal($"{server.BaseUri}api/subtitle/7/1000?token=media-1", subtitles[0].Uri);
        Assert.Equal(expected, subtitles.ToList().FindIndex(subtitle => subtitle.Selected));
    }

    [Theory]
    [InlineData(200, PlaybackEnd.Interrupted, "从刚才的位置继续", false)]
    [InlineData(200, PlaybackEnd.FailedToStart, "视频文件被移走", false)]
    [InlineData(404, PlaybackEnd.FailedToStart, "不在服务器的媒体库里", false)]
    [InlineData(401, PlaybackEnd.Interrupted, "重新登录后可以继续播放", true)]
    public async Task AStoppedVideoIsExplainedByAskingTheServer(int status, PlaybackEnd end, string expected, bool needsSignIn)
    {
        using var server = new FakeServer(request => Answer(request, status));
        var problem = await PlaybackSupport.DescribeProblemAsync(new MediaTreeApiClient(server.BaseUri), 7, end);

        Assert.Contains(expected, problem.Message);
        Assert.Equal(needsSignIn, problem.NeedsSignIn);
    }

    [Fact]
    public async Task AServerThatIsDownIsNamed()
    {
        var api = new MediaTreeApiClient(new Uri($"http://127.0.0.1:{FakeServer.ClosedPort()}/"));
        var problem = await PlaybackSupport.DescribeProblemAsync(api, 7, PlaybackEnd.Interrupted);

        Assert.StartsWith("播放中断了。", problem.Message);
        Assert.Contains("拒绝了连接", problem.Message);
    }

    [Fact]
    public void ThePlayerGetsTheRootsTheSystemTrusts()
    {
        using var folder = new TemporaryDirectory();
        var path = folder.File("roots.pem");
        TrustedRoots.WriteBundle(path);

        var bundle = new X509Certificate2Collection();
        bundle.ImportFromPemFile(path);
        Assert.NotEmpty(bundle);
        Assert.Equal(bundle.Count, bundle.Select(certificate => certificate.Thumbprint).Distinct().Count());
    }
}
