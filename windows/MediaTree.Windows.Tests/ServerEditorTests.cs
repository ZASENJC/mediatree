using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class ServerEditorTests : IDisposable
{
    private readonly TemporaryDirectory _directory = new();
    private string? _password;
    private readonly FakeServer _server;

    public ServerEditorTests()
    {
        _server = new FakeServer(Answer);
    }

    public void Dispose()
    {
        _server.Dispose();
        _directory.Dispose();
    }

    private FakeResponse Answer(FakeRequest request) => request.Path switch
    {
        "/api/version" => FakeResponse.Json("""{"version":"1.1.02"}"""),
        "/api/auth/status" => FakeResponse.Json($$"""{"auth_configured":{{(_password is null ? "false" : "true")}}}"""),
        "/api/auth/setup" => Setup(request),
        "/api/auth/login" when _password is not null && request.Body.Contains($"\"password\":\"{_password}\"") => FakeResponse.Json("""{"token":"t","ok":true}"""),
        "/api/auth/login" => FakeResponse.Detail(401, "Invalid credentials"),
        _ => FakeResponse.NotFound,
    };

    private FakeResponse Setup(FakeRequest request)
    {
        _password = request.Body.Split("\"password\":\"")[1].Split('"')[0];
        return FakeResponse.Json("""{"token":"t","ok":true}""");
    }

    private ServerEditor Editor(MediaSourceProfileRecord? editing = null)
        => new(editing, _directory.File("servers.json"), _directory.File("accounts.json"));

    private ServerForm Form(string password, string name = "", string username = "admin", string? address = null)
        => new(MediaSourceKind.RemoteMediaTree, name, address ?? $"127.0.0.1:{_server.Port}/", username, password);

    [Fact]
    public async Task OnlyAWorkingServerIsSaved()
    {
        _password = "right-password";
        using var editor = Editor();

        var refused = await editor.SaveAsync(Form("wrong"));
        Assert.Null(refused.Saved);
        Assert.Equal(ConnectionOutcome.WrongPassword, refused.Result.Outcome);
        Assert.False(File.Exists(_directory.File("servers.json")));
        Assert.False(File.Exists(_directory.File("accounts.json")));

        var saved = (await editor.SaveAsync(Form("right-password", username: " admin "))).Saved!;
        Assert.Equal($"127.0.0.1:{_server.Port}", saved.DisplayName);
        Assert.Equal(_server.BaseUri.ToString(), saved.Endpoint);
        Assert.Equal(new MediaSourceCredentials("admin", "right-password"), MediaSourceCredentialStore.Load(saved.Id, _directory.File("accounts.json")));
    }

    [Fact]
    public async Task ABrandNewServerGetsItsAdministrator()
    {
        using var editor = Editor();
        Assert.Equal(ConnectionOutcome.NeedsAdmin, (await editor.SaveAsync(Form("new-password"))).Result.Outcome);
        Assert.Equal(ConnectionOutcome.NeedsAccount, (await editor.CreateAdminAsync(Form("short"))).Result.Outcome);
        Assert.Null(_password);
        Assert.NotNull((await editor.CreateAdminAsync(Form("new-password"))).Saved);
        Assert.Equal("new-password", _password);
    }

    [Fact]
    public async Task EditingKeepsThePasswordUnlessItIsReplaced()
    {
        _password = "right-password";
        using var adding = Editor();
        var nas = (await adding.SaveAsync(Form("right-password", "NAS"))).Saved!;

        // The server moved: same account, new address.
        using var moved = new FakeServer(Answer);
        using var editor = Editor(nas);
        var saved = (await editor.SaveAsync(Form("", "NAS", address: moved.BaseUri.ToString()))).Saved!;
        Assert.Equal(nas.Id, saved.Id);
        Assert.Equal(moved.BaseUri.ToString(), saved.Endpoint);
        Assert.Equal("right-password", MediaSourceCredentialStore.Load(saved.Id, _directory.File("accounts.json"))!.Secret);

        // A different user name never gets the old password.
        Assert.Equal(ConnectionOutcome.NeedsAccount, (await editor.SaveAsync(Form("", "NAS", username: "someone"))).Result.Outcome);
    }

    [Fact]
    public async Task RenamingWorksWhileTheServerIsOff()
    {
        _password = "right-password";
        using var adding = Editor();
        var nas = (await adding.SaveAsync(Form("right-password", "NAS"))).Saved!;
        _server.Dispose();

        using var editor = Editor(nas);
        Assert.Equal("书房", (await editor.SaveAsync(Form("", "书房", address: nas.Endpoint))).Saved!.DisplayName);
    }
}
