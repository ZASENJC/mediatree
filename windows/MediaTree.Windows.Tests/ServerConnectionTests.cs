using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class ServerConnectionTests
{
    private const string Version = """{"version":"1.1.02"}""";

    private static FakeResponse MediaTree(FakeRequest request, string version = Version, bool hasAdmin = true) => request.Path switch
    {
        "/api/version" => FakeResponse.Json(version),
        "/api/auth/status" => FakeResponse.Json($$"""{"need_auth":true,"auth_configured":{{(hasAdmin ? "true" : "false")}}}"""),
        "/api/auth/login" when request.Body.Contains("\"password\":\"right-password\"") => FakeResponse.Json("""{"token":"t","ok":true}"""),
        "/api/auth/login" => FakeResponse.Detail(401, "Invalid credentials"),
        _ => FakeResponse.NotFound,
    };

    private static async Task<ConnectionTestResult> TestAsync(string address, string password = "right-password", MediaSourceKind kind = MediaSourceKind.RemoteMediaTree)
    {
        using var tester = new ServerConnectionTester();
        return await tester.TestAsync(kind, address, "admin", password);
    }

    [Fact]
    public async Task AWorkingServerAndAccountSucceed()
    {
        using var server = new FakeServer(request => MediaTree(request));
        var result = await TestAsync($"127.0.0.1:{server.Port}/browse?x=1");
        Assert.Equal(ConnectionOutcome.Connected, result.Outcome);
        Assert.Equal(server.BaseUri, result.Endpoint);
        Assert.Equal("1.1.02", result.ServerVersion);
    }

    [Fact]
    public async Task AWrongPasswordIsNamedAndTriedOnce()
    {
        using var server = new FakeServer(request => MediaTree(request));
        var result = await TestAsync(server.BaseUri.ToString(), "wrong");
        Assert.Equal(ConnectionOutcome.WrongPassword, result.Outcome);
        Assert.Contains("密码", result.Message);
        Assert.DoesNotContain("wrong", result.Message);
        Assert.Equal(1, server.Count("/api/auth/login"));
    }

    [Fact]
    public async Task ABlankAccountStillConfirmsTheServer()
    {
        using var server = new FakeServer(request => MediaTree(request));
        var result = await TestAsync(server.BaseUri.ToString(), "");
        Assert.Equal(ConnectionOutcome.NeedsAccount, result.Outcome);
        Assert.Equal(0, server.Count("/api/auth/login"));
    }

    [Fact]
    public async Task NothingListeningIsUnreachable()
    {
        var result = await TestAsync($"127.0.0.1:{FakeServer.ClosedPort()}");
        Assert.Equal(ConnectionOutcome.Unreachable, result.Outcome);
        Assert.Contains("拒绝了连接", result.Message);
    }

    [Fact]
    public async Task AnUnknownNameIsUnreachable()
    {
        var result = await TestAsync("https://mediatree-does-not-exist.invalid");
        Assert.Equal(ConnectionOutcome.Unreachable, result.Outcome);
        Assert.Contains("mediatree-does-not-exist.invalid", result.Message);
    }

    [Theory]
    [InlineData("text/html", "<html>router</html>")]
    [InlineData("application/json", """{"hello":"world"}""")]
    [InlineData("application/json", "[]")]
    public async Task AnotherProgramIsNotMediaTree(string contentType, string body)
    {
        using var server = new FakeServer(_ => new FakeResponse(200, body, contentType));
        Assert.Equal(ConnectionOutcome.NotMediaServer, (await TestAsync(server.BaseUri.ToString())).Outcome);
        Assert.Equal(0, server.Count("/api/auth/login"));
    }

    [Theory]
    [InlineData("""{"version":"1.0.07"}""")]
    [InlineData("""{"version":"1.0.14"}""")]
    public async Task AnOldServerIsRefusedBeforeTheLogin(string version)
    {
        using var server = new FakeServer(request => MediaTree(request, version));
        var result = await TestAsync(server.BaseUri.ToString());
        Assert.Equal(ConnectionOutcome.TooOld, result.Outcome);
        Assert.Contains(AppVersion.MinimumServerVersion, result.Message);
        Assert.Equal(0, server.Count("/api/auth/login"));
    }

    [Fact]
    public async Task AServerWithoutAVersionEndpointIsTooOld()
    {
        using var server = new FakeServer(request => request.Path == "/api/health" ? FakeResponse.Json("""{"status":"ok"}""") : FakeResponse.NotFound);
        Assert.Equal(ConnectionOutcome.TooOld, (await TestAsync(server.BaseUri.ToString())).Outcome);
    }

    [Fact]
    public async Task ASelfSignedCertificateIsNeverAccepted()
    {
        using var server = new FakeServer(request => MediaTree(request), https: true);
        var result = await TestAsync(server.BaseUri.ToString());
        Assert.Equal(ConnectionOutcome.Certificate, result.Outcome);
        Assert.Contains("证书", result.Message);
        Assert.Empty(server.Requests);
    }

    [Fact]
    public async Task ALockedOutAddressShowsTheServersExplanation()
    {
        using var server = new FakeServer(request => request.Path == "/api/auth/login"
            ? FakeResponse.Detail(429, "登录失败次数过多，请 8 秒后再试") with { Headers = [("Retry-After", "8")] }
            : MediaTree(request));
        var result = await TestAsync(server.BaseUri.ToString());
        Assert.Equal(ConnectionOutcome.RateLimited, result.Outcome);
        Assert.Equal("登录失败次数过多，请 8 秒后再试", result.Message);
    }

    [Fact]
    public async Task ADamagedServerConfigIsAServerProblem()
    {
        using var server = new FakeServer(request => request.Path == "/api/auth/login" ? FakeResponse.Detail(503, "config.json 无法读取") : MediaTree(request));
        var result = await TestAsync(server.BaseUri.ToString());
        Assert.Equal(ConnectionOutcome.ServerProblem, result.Outcome);
        Assert.Contains("config.json 无法读取", result.Message);
    }

    [Fact]
    public async Task ARedirectRevealsTheRealAddress()
    {
        using var target = new FakeServer(request => MediaTree(request));
        using var proxy = new FakeServer(request => new FakeResponse(301, "") { Headers = [("Location", $"{target.BaseUri}{request.Path[1..]}")] });
        var result = await TestAsync(proxy.BaseUri.ToString());
        Assert.Equal(ConnectionOutcome.Connected, result.Outcome);
        Assert.Equal(target.BaseUri, result.Endpoint);
        Assert.Equal(0, proxy.Count("/api/auth/login"));
    }

    [Fact]
    public async Task ARedirectToALoginPortalIsNotMediaTree()
    {
        using var portal = new FakeServer(_ => new FakeResponse(302, "") { Headers = [("Location", "/portal/login")] });
        Assert.Equal(ConnectionOutcome.NotMediaServer, (await TestAsync(portal.BaseUri.ToString())).Outcome);
    }

    [Fact]
    public async Task ANewServerOffersToCreateItsAdministrator()
    {
        var created = "";
        using var server = new FakeServer(request =>
        {
            if (request.Path != "/api/auth/setup")
            {
                return MediaTree(request, hasAdmin: created.Length > 0);
            }

            created = request.Body;
            return FakeResponse.Json("""{"token":"first","ok":true}""");
        });
        Assert.Equal(ConnectionOutcome.NeedsAdmin, (await TestAsync(server.BaseUri.ToString(), "")).Outcome);

        using var tester = new ServerConnectionTester();
        Assert.Equal(ConnectionOutcome.NeedsAccount, (await tester.CreateAdminAsync(server.BaseUri, " ", "right-password")).Outcome);
        Assert.Contains("8", (await tester.CreateAdminAsync(server.BaseUri, "admin", "short")).Message);
        Assert.Equal("", created);
        Assert.True((await tester.CreateAdminAsync(server.BaseUri, " admin ", "right-password")).Succeeded);
        Assert.Contains("\"username\":\"admin\"", created);
        Assert.True((await TestAsync(server.BaseUri.ToString())).Succeeded);
    }

    [Fact]
    public async Task SomebodyElseCreatingTheAdministratorFirstIsExplained()
    {
        using var server = new FakeServer(_ => FakeResponse.Detail(409, "Auth already configured"));
        using var tester = new ServerConnectionTester();
        Assert.Contains("已经有管理员", (await tester.CreateAdminAsync(server.BaseUri, "admin", "right-password")).Message);
    }

    [Theory]
    [InlineData(MediaSourceKind.Jellyfin, "X-Emby-Authorization", "MediaBrowser ")]
    [InlineData(MediaSourceKind.Emby, "Authorization", "Emby ")]
    public async Task JellyfinAndEmbyAreCheckedTheSameWay(MediaSourceKind kind, string header, string prefix)
    {
        using var server = new FakeServer(request => request.Path switch
        {
            "/System/Info/Public" => FakeResponse.Json("""{"Version":"10.10.3"}"""),
            "/Users/AuthenticateByName" => FakeResponse.Json("""{"AccessToken":"t","User":{"Id":"u"}}"""),
            _ => FakeResponse.NotFound,
        });
        var result = await TestAsync(server.BaseUri.ToString(), kind: kind);
        Assert.True(result.Succeeded, result.Message);
        var login = server.Requests.Last();
        Assert.Contains("\"Username\":\"admin\"", login.Body);
        Assert.StartsWith(prefix, login.Headers[header]);
        Assert.DoesNotContain("right-password", login.Headers[header]);
    }

    [Fact]
    public async Task AMediaTreeServerIsNotJellyfin()
    {
        using var server = new FakeServer(request => MediaTree(request));
        Assert.Equal(ConnectionOutcome.NotMediaServer, (await TestAsync(server.BaseUri.ToString(), kind: MediaSourceKind.Jellyfin)).Outcome);
    }
}
