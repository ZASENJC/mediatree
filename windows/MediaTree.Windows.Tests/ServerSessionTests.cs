using MediaTree.Windows.Models;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

/// <summary>Expired sessions, dropped connections and switching servers, over real HTTP.</summary>
public sealed class ServerSessionTests
{
    private static readonly MediaSourceCredentials Account = new("admin", "right-password");

    /// <summary>A server whose sessions can be revoked and whose password can change behind the client's back.</summary>
    private sealed class SessionServer
    {
        private int _issued;
        public string Password { get; set; } = Account.Secret;
        public string ValidToken { get; set; } = "";

        public FakeResponse Answer(FakeRequest request)
        {
            if (request.Path == "/api/auth/login")
            {
                if (!request.Body.Contains($"\"password\":\"{Password}\""))
                {
                    return FakeResponse.Detail(401, "Invalid credentials");
                }

                ValidToken = $"token-{Interlocked.Increment(ref _issued)}";
                return FakeResponse.Json($$"""{"token":"{{ValidToken}}","ok":true}""");
            }

            if (request.Authorization != $"Bearer {ValidToken}" || ValidToken.Length == 0)
            {
                return FakeResponse.Detail(401, "Unauthorized");
            }

            return request.Path switch
            {
                "/api/media-roots" => FakeResponse.Json("""{"items":[{"path":"/media/a","label":"a"}]}"""),
                "/api/movies/7/cover" => FakeResponse.Json("""{"ok":true}"""),
                _ => FakeResponse.NotFound,
            };
        }
    }

    private static MediaTreeApiClient Client(FakeServer server)
    {
        var api = new MediaTreeApiClient(server.BaseUri);
        api.UseAccount(Account);
        return api;
    }

    [Fact]
    public async Task AnExpiredSessionIsRenewedOnceForManyRequests()
    {
        var state = new SessionServer();
        using var server = new FakeServer(state.Answer);
        using var api = Client(server);
        var expired = 0;
        api.SessionExpired += (_, _) => expired++;
        api.SetBearerToken("stale");

        var results = await Task.WhenAll(Enumerable.Range(0, 8).Select(_ => api.GetMediaRootsAsync()));

        Assert.All(results, result => Assert.Single(result.Items));
        Assert.Equal(1, server.Count("/api/auth/login"));
        Assert.Equal(0, expired);
    }

    [Fact]
    public async Task AnUploadIsSentAgainAfterRenewingTheSession()
    {
        using var directory = new TemporaryDirectory();
        File.WriteAllText(directory.File("cover.jpg"), "picture-bytes");
        using var server = new FakeServer(new SessionServer().Answer);
        using var api = Client(server);

        Assert.True((await api.UploadMovieCoverAsync(7, directory.File("cover.jpg"))).Ok);
        Assert.Contains("picture-bytes", server.Requests.Last().Body);
    }

    [Fact]
    public async Task AChangedPasswordAsksTheUserAndDoesNotHammerTheServer()
    {
        var state = new SessionServer { Password = "changed-elsewhere" };
        using var server = new FakeServer(state.Answer);
        using var api = Client(server);
        var expired = 0;
        api.SessionExpired += (_, _) => expired++;

        for (var attempt = 0; attempt < 4; attempt++)
        {
            var error = await Assert.ThrowsAsync<MediaServerException>(() => api.GetMediaRootsAsync());
            Assert.Equal(ServerErrorKind.Unauthorized, error.Kind);
        }

        Assert.Equal(4, expired);
        Assert.Equal(1, server.Count("/api/auth/login"));

        // Signing in by hand puts everything back to normal.
        api.SetBearerToken((await api.LoginAsync("admin", "changed-elsewhere")).Token);
        Assert.Single((await api.GetMediaRootsAsync()).Items);
    }

    [Fact]
    public async Task ALoginLockoutIsReportedInsteadOfAskingForThePassword()
    {
        using var server = new FakeServer(request => request.Path == "/api/auth/login"
            ? FakeResponse.Detail(429, "请稍后再试") with { Headers = [("Retry-After", "4")] }
            : FakeResponse.Detail(401, "Unauthorized"));
        using var api = Client(server);
        var expired = 0;
        api.SessionExpired += (_, _) => expired++;

        var error = await Assert.ThrowsAsync<MediaServerException>(() => api.GetMediaRootsAsync());

        Assert.Equal(ServerErrorKind.RateLimited, error.Kind);
        Assert.Equal(TimeSpan.FromSeconds(4), error.RetryAfter);
        Assert.Equal(0, expired);
    }

    [Fact]
    public async Task LosingAndRegainingTheServerIsAnnounced()
    {
        var down = true;
        using var server = new FakeServer(request => down ? new FakeResponse(502, "<html>bad gateway</html>", "text/html") : FakeResponse.Json("""{"items":[]}"""));
        using var api = Client(server);
        var changes = new List<bool>();
        api.LinkChanged += (_, args) => changes.Add(args.IsConnected);

        var error = await Assert.ThrowsAsync<MediaServerException>(() => api.GetMediaRootsAsync());
        Assert.True(error.IsConnectionProblem);
        Assert.DoesNotContain("html", error.Message);
        down = false;
        await api.GetMediaRootsAsync();
        await api.GetMediaRootsAsync();

        Assert.Equal([false, true], changes);
    }

    [Fact]
    public async Task AStoppedServerGivesAPlainMessage()
    {
        using var api = new MediaTreeApiClient(new Uri($"http://127.0.0.1:{FakeServer.ClosedPort()}/"));
        var error = await Assert.ThrowsAsync<MediaServerException>(() => api.GetMediaRootsAsync());
        Assert.Equal(ServerErrorKind.Unreachable, error.Kind);
        Assert.Contains("拒绝了连接", error.Message);
    }

    [Fact]
    public async Task CancellingARequestIsNotALostConnection()
    {
        using var server = new FakeServer(_ => FakeResponse.Json("{}") with { Delay = TimeSpan.FromSeconds(5) });
        using var api = Client(server);
        var changes = 0;
        api.LinkChanged += (_, _) => changes++;
        using var cancellation = new CancellationTokenSource(TimeSpan.FromMilliseconds(200));

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => api.GetMediaRootsAsync(cancellation.Token));

        Assert.Equal(0, changes);
    }

    [Theory]
    [InlineData(400, "目录不能为空", ServerErrorKind.Rejected, "目录不能为空")]
    [InlineData(404, "media_root not found", ServerErrorKind.NotFound, "media_root not found")]
    [InlineData(409, "已有更新在进行", ServerErrorKind.Conflict, "已有更新在进行")]
    [InlineData(500, "Update failed", ServerErrorKind.ServerError, "Update failed")]
    public async Task ServerExplanationsAreKept(int status, string detail, ServerErrorKind kind, string expected)
    {
        using var server = new FakeServer(_ => FakeResponse.Detail(status, detail));
        using var api = Client(server);
        var error = await Assert.ThrowsAsync<MediaServerException>(() => api.GetMediaRootsAsync());
        Assert.Equal(kind, error.Kind);
        Assert.Contains(expected, error.Message);
    }

    [Fact]
    public async Task ABrokenDownloadLeavesNoFileBehind()
    {
        using var directory = new TemporaryDirectory();
        using var server = new FakeServer(_ => new FakeResponse(200, "only-the-start", "application/gzip") { DeclaredLength = 4096 });
        using var api = Client(server);

        await Assert.ThrowsAsync<MediaServerException>(() => api.DownloadBackupAsync("core", directory.File("backup.tar.gz")));

        Assert.Empty(Directory.GetFiles(directory.Path));
    }

    [Fact]
    public async Task AScanRequestThatStaysOpenDoesNotHoldUpTheCaller()
    {
        using var server = new FakeServer(_ => FakeResponse.Json("{}") with { Delay = TimeSpan.FromSeconds(20) });
        using var api = Client(server);

        await new LibraryService(api).StartScanAsync("/media/a").WaitAsync(TimeSpan.FromSeconds(6));

        Assert.Equal(1, server.Count("/api/scan"));
    }

    [Fact]
    public async Task ARefusedScanIsReported()
    {
        using var server = new FakeServer(_ => FakeResponse.Detail(400, "media_root disabled"));
        using var api = Client(server);
        await Assert.ThrowsAsync<MediaServerException>(() => new LibraryService(api).StartScanAsync("/media/a"));
    }

    [Fact]
    public async Task ACoverAddressTheServerCannotReadIsUploadedInstead()
    {
        using var pictures = new FakeServer(_ => new FakeResponse(200, "remote-picture", "image/jpeg"));
        using var server = new FakeServer(request => request.Headers["Content-Type"].StartsWith("multipart/")
            ? FakeResponse.Json("""{"ok":true}""")
            : FakeResponse.Detail(400, "No cover provided"));
        using var api = Client(server);

        Assert.True((await api.ChangeMovieCoverAsync(7, $"{pictures.BaseUri}poster.jpg")).Ok);

        Assert.Contains("remote-picture", server.Requests.Last().Body);
        Assert.Equal("", pictures.Requests.Single().Authorization);
    }

    [Theory]
    [InlineData("""[{"index":2,"codec":"ass","language":"chi","title":"简体","is_external":false},{"index":1000,"language":"und","name":"a.srt","is_external":true}]""")]
    [InlineData("""{"tracks":[{"index":2,"is_external":false},{"index":1000,"is_external":true}]}""")]
    public async Task SubtitleListsAreReadInBothShapes(string json)
    {
        using var server = new FakeServer(_ => FakeResponse.Json(json));
        using var api = Client(server);
        var tracks = await api.GetSubtitleTracksAsync(7);
        Assert.Equal([2, 1000], tracks.Select(track => track.Index));
        Assert.True(tracks[1].IsExternal);
    }

    [Fact]
    public async Task SwitchingServersMovesTheEventsAndDropsTheOldClient()
    {
        using var first = new FakeServer(_ => FakeResponse.Detail(401, "Unauthorized"));
        using var second = new FakeServer(_ => FakeResponse.Detail(401, "Unauthorized"));
        using var directory = new TemporaryDirectory();
        using var session = new ServerSession(directory.File("accounts.json"));
        var expired = 0;
        session.SessionExpired += (_, _) => expired++;
        var firstProvider = Provider(first);
        var secondProvider = Provider(second);

        session.Activate(Record("one", first), firstProvider);
        session.Activate(Record("two", second), secondProvider);

        Assert.Equal("two", session.Source!.Id);
        await Assert.ThrowsAsync<MediaServerException>(() => secondProvider.Services.Api.GetMediaRootsAsync());
        Assert.Equal(1, expired);
        await Assert.ThrowsAsync<ObjectDisposedException>(() => firstProvider.Services.Api.GetMediaRootsAsync());
        Assert.Equal(1, expired);
    }

    [Fact]
    public async Task AFailedSwitchKeepsTheCurrentServer()
    {
        using var server = new FakeServer(new SessionServer().Answer);
        using var directory = new TemporaryDirectory();
        using var session = new ServerSession(directory.File("accounts.json"));
        var provider = Provider(server);
        session.Activate(Record("one", server), provider);

        var missing = new MediaSourceProfileRecord("two", MediaSourceKind.RemoteMediaTree, "没有账号", "http://127.0.0.1:1/");
        var error = await Assert.ThrowsAsync<MediaServerException>(() => session.ConnectAsync(missing));

        Assert.Contains("没有账号", error.Message);
        Assert.Same(provider, session.Active);
        Assert.Single((await provider.Services.Api.GetMediaRootsAsync()).Items);
    }

    [Fact]
    public async Task ARefusedAccountCanBeCorrectedInPlace()
    {
        var state = new SessionServer { Password = "changed-elsewhere" };
        using var server = new FakeServer(state.Answer);
        using var directory = new TemporaryDirectory();
        using var session = new ServerSession(directory.File("accounts.json"));
        session.OpenSignedOut(Record("one", server));
        var api = session.Active!.Services.Api;
        await Assert.ThrowsAsync<MediaServerException>(() => api.GetMediaRootsAsync());
        Assert.Equal(0, server.Count("/api/auth/login"));

        var refused = await Assert.ThrowsAsync<MediaServerException>(() => session.SignInAsync("admin", "wrong"));
        Assert.Contains("密码", refused.Message);
        await session.SignInAsync("admin", "changed-elsewhere");
        Assert.Single((await api.GetMediaRootsAsync()).Items);

        Assert.Equal("admin", session.SavedUsername);

        // The new password is what renews the session from now on.
        state.ValidToken = "";
        Assert.Single((await api.GetMediaRootsAsync()).Items);
    }

    private static MediaSourceProfileRecord Record(string id, FakeServer server)
        => new(id, MediaSourceKind.RemoteMediaTree, id, server.BaseUri.ToString());

    private static MediaProvider Provider(FakeServer server)
        => MediaProviderFactory.Create(new MediaSourceProfile(MediaSourceKind.RemoteMediaTree, "NAS", server.BaseUri), Account);
}
