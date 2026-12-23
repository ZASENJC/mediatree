using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Models;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Providers.Jellyfin;

namespace MediaTree.Windows.Services;

public enum ConnectionOutcome
{
    Connected,
    /// <summary>The server is fine but nobody has created its administrator yet.</summary>
    NeedsAdmin,
    /// <summary>The server is fine; the form still lacks a user name or password.</summary>
    NeedsAccount,
    InvalidAddress,
    Unreachable,
    TimedOut,
    Certificate,
    NotMediaServer,
    TooOld,
    WrongPassword,
    RateLimited,
    ServerProblem,
}

/// <param name="Endpoint">The address that answered; save this one, not what the user typed.</param>
public sealed record ConnectionTestResult(
    ConnectionOutcome Outcome,
    string Message,
    Uri? Endpoint = null,
    string ServerVersion = "")
{
    public bool Succeeded => Outcome == ConnectionOutcome.Connected;
}

/// <summary>Checks an address and an account step by step, so the user learns exactly what is wrong.</summary>
public sealed class ServerConnectionTester : IDisposable
{
    private const int MaxRedirects = 3;
    private const int MinimumPasswordLength = 8;
    private static readonly TimeSpan ProbeTimeout = TimeSpan.FromSeconds(12);
    private readonly HttpClient _httpClient = new(ServerTransport.CreateHandler()) { Timeout = ProbeTimeout };

    public async Task<ConnectionTestResult> TestAsync(
        MediaSourceKind kind,
        string address,
        string username,
        string password,
        CancellationToken cancellationToken = default)
    {
        IReadOnlyList<Uri> candidates;
        try
        {
            candidates = ServerAddress.Candidates(kind, address);
        }
        catch (FormatException ex)
        {
            return new ConnectionTestResult(ConnectionOutcome.InvalidAddress, ex.Message);
        }

        ConnectionTestResult? firstFailure = null;
        foreach (var candidate in candidates)
        {
            var probe = await ProbeAsync(kind, candidate, cancellationToken);
            if (probe.Succeeded)
            {
                return await TestAccountAsync(kind, probe, username.Trim(), password, cancellationToken);
            }

            firstFailure ??= probe;
            if (probe.Outcome is ConnectionOutcome.TooOld or ConnectionOutcome.Certificate)
            {
                return probe;
            }
        }

        return firstFailure!;
    }

    /// <summary>Creates the administrator of a brand-new MediaTree server and returns its first session.</summary>
    public async Task<ConnectionTestResult> CreateAdminAsync(
        Uri endpoint,
        string username,
        string password,
        CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(username))
        {
            return new ConnectionTestResult(ConnectionOutcome.NeedsAccount, "请填写要创建的管理员用户名。", endpoint);
        }

        if (password.Length < MinimumPasswordLength)
        {
            return new ConnectionTestResult(ConnectionOutcome.NeedsAccount, $"管理员密码至少要 {MinimumPasswordLength} 位。", endpoint);
        }

        using var api = new MediaTreeApiClient(endpoint);
        try
        {
            await api.SetupAuthAsync(username.Trim(), password, cancellationToken);
            return new ConnectionTestResult(ConnectionOutcome.Connected, "管理员已创建，可以开始使用了。", endpoint);
        }
        catch (MediaServerException ex) when (ex.Kind == ServerErrorKind.Conflict)
        {
            return new ConnectionTestResult(ConnectionOutcome.WrongPassword, "这台服务器刚刚已经有管理员了，请用那个账号登录。", endpoint);
        }
        catch (MediaServerException ex)
        {
            return FromError(ex, endpoint);
        }
    }

    private async Task<ConnectionTestResult> TestAccountAsync(
        MediaSourceKind kind,
        ConnectionTestResult probe,
        string username,
        string password,
        CancellationToken cancellationToken)
    {
        var endpoint = probe.Endpoint!;
        using IMediaApiClient api = kind == MediaSourceKind.RemoteMediaTree
            ? new MediaTreeApiClient(endpoint)
            : new JellyfinCompatibleApiClient(endpoint, kind);
        try
        {
            if (!(await api.GetAuthStatusAsync(cancellationToken)).AuthConfigured)
            {
                return probe with
                {
                    Outcome = ConnectionOutcome.NeedsAdmin,
                    Message = $"已经找到服务器（{probe.Message}），但它还没有管理员。填好用户名和密码（至少 {MinimumPasswordLength} 位），可以直接在这里创建。",
                };
            }

            if (username.Length == 0 || password.Length == 0)
            {
                return probe with
                {
                    Outcome = ConnectionOutcome.NeedsAccount,
                    Message = $"已经找到服务器（{probe.Message}）。请填写用户名和密码。",
                };
            }

            var login = await api.LoginAsync(username, password, cancellationToken);
            return string.IsNullOrWhiteSpace(login.Token)
                ? probe with { Outcome = ConnectionOutcome.NotMediaServer, Message = "服务器的登录回应不完整，请确认地址没有写错。" }
                : probe with { Message = $"连接成功（{probe.Message}）。" };
        }
        catch (MediaServerException ex)
        {
            return FromError(ex, endpoint) with { ServerVersion = probe.ServerVersion };
        }
    }

    private async Task<ConnectionTestResult> ProbeAsync(MediaSourceKind kind, Uri candidate, CancellationToken cancellationToken)
    {
        var path = kind == MediaSourceKind.RemoteMediaTree ? "api/version" : "System/Info/Public";
        try
        {
            var (endpoint, info) = await GetIdentityAsync(candidate, path, cancellationToken);
            return kind == MediaSourceKind.RemoteMediaTree
                ? await JudgeMediaTreeAsync(endpoint, info, cancellationToken)
                : JudgeJellyfin(kind, endpoint, info);
        }
        catch (HttpRequestException ex)
        {
            return FromError(MediaServerException.FromTransport(ex, candidate), candidate);
        }
        catch (OperationCanceledException ex) when (!cancellationToken.IsCancellationRequested)
        {
            return FromError(MediaServerException.TimedOut(candidate, ex), candidate);
        }
    }

    private async Task<ConnectionTestResult> JudgeMediaTreeAsync(Uri endpoint, JsonElement? info, CancellationToken cancellationToken)
    {
        var version = ReadText(info, "version");
        if (version.Length == 0)
        {
            var (_, health) = await GetIdentityAsync(endpoint, "api/health", cancellationToken);
            return ReadText(health, "status").Length > 0
                ? new ConnectionTestResult(ConnectionOutcome.TooOld, TooOldMessage("版本未知"), endpoint)
                : new ConnectionTestResult(
                    ConnectionOutcome.NotMediaServer,
                    $"{endpoint.GetLeftPart(UriPartial.Authority)} 有回应，但不是 MediaTree。请检查地址和端口。",
                    endpoint);
        }

        return AppVersion.IsOlder(version, AppVersion.MinimumServerVersion)
            ? new ConnectionTestResult(ConnectionOutcome.TooOld, TooOldMessage($"版本 {version}"), endpoint, version)
            : new ConnectionTestResult(ConnectionOutcome.Connected, $"MediaTree {version}", endpoint, version);
    }

    private static ConnectionTestResult JudgeJellyfin(MediaSourceKind kind, Uri endpoint, JsonElement? info)
    {
        var version = ReadText(info, "Version");
        return version.Length == 0
            ? new ConnectionTestResult(
                ConnectionOutcome.NotMediaServer,
                $"{endpoint.GetLeftPart(UriPartial.Authority)} 有回应，但不是 {kind}。请检查服务器类型、地址和端口。",
                endpoint)
            : new ConnectionTestResult(ConnectionOutcome.Connected, $"{kind} {version}", endpoint, version);
    }

    private static string TooOldMessage(string version)
        => $"这台 MediaTree 服务器太旧（{version}），这个程序需要 {AppVersion.MinimumServerVersion} 或更新的版本。请先更新服务器。";

    /// <summary>Reads a public JSON document. A redirect that keeps the path tells us the server's real address.</summary>
    private async Task<(Uri Endpoint, JsonElement? Json)> GetIdentityAsync(Uri endpoint, string path, CancellationToken cancellationToken)
    {
        for (var hop = 0; ; hop++)
        {
            using var response = await _httpClient.GetAsync(new Uri(endpoint, path), cancellationToken);
            if (hop < MaxRedirects && RedirectedEndpoint(endpoint, path, response) is { } next)
            {
                endpoint = next;
                continue;
            }

            if (!response.IsSuccessStatusCode)
            {
                return (endpoint, null);
            }

            try
            {
                using var document = JsonDocument.Parse(await response.Content.ReadAsStringAsync(cancellationToken));
                return (endpoint, document.RootElement.Clone());
            }
            catch (Exception ex) when (ex is JsonException or IOException)
            {
                return (endpoint, null);
            }
        }
    }

    private static Uri? RedirectedEndpoint(Uri endpoint, string path, HttpResponseMessage response)
    {
        if ((int)response.StatusCode is < 300 or >= 400 || response.Headers.Location is not { } location)
        {
            return null;
        }

        var target = new Uri(new Uri(endpoint, path), location);
        var downgrade = endpoint.Scheme == Uri.UriSchemeHttps && target.Scheme != Uri.UriSchemeHttps;
        if (downgrade
            || target.Scheme is not ("http" or "https")
            || !target.AbsolutePath.EndsWith($"/{path}", StringComparison.OrdinalIgnoreCase))
        {
            return null;
        }

        return new Uri(target.GetLeftPart(UriPartial.Path)[..^path.Length]);
    }

    private static string ReadText(JsonElement? json, string name)
        => json is { ValueKind: JsonValueKind.Object } root
            && root.TryGetProperty(name, out var value)
            && value.ValueKind == JsonValueKind.String
                ? value.GetString() ?? ""
                : "";

    private static ConnectionTestResult FromError(MediaServerException ex, Uri endpoint)
        => new(
            ex.Kind switch
            {
                ServerErrorKind.Unreachable => ConnectionOutcome.Unreachable,
                ServerErrorKind.Timeout => ConnectionOutcome.TimedOut,
                ServerErrorKind.Certificate => ConnectionOutcome.Certificate,
                ServerErrorKind.Unauthorized => ConnectionOutcome.WrongPassword,
                ServerErrorKind.RateLimited => ConnectionOutcome.RateLimited,
                ServerErrorKind.BadResponse => ConnectionOutcome.NotMediaServer,
                _ => ConnectionOutcome.ServerProblem,
            },
            ex.Message,
            endpoint);

    public void Dispose()
    {
        _httpClient.Dispose();
    }
}
