using System;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Http.Json;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace MediaTree.Windows.Services;

/// <summary>
/// Sends requests to one media server: turns failures into <see cref="MediaServerException"/>,
/// signs in again once when the session has expired, and reports when the server goes away or comes back.
/// </summary>
public sealed class ServerTransport : IDisposable
{
    public static readonly TimeSpan DefaultTimeout = TimeSpan.FromSeconds(30);
    public static readonly TimeSpan LongTimeout = TimeSpan.FromMinutes(10);
    public static readonly TimeSpan TransferTimeout = TimeSpan.FromHours(2);
    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(8);

    private readonly HttpClient _httpClient;
    private readonly JsonSerializerOptions _jsonOptions;
    private readonly SemaphoreSlim _loginLock = new(1, 1);
    private int _sessionGeneration;
    private bool _loginRejected;
    private bool _offline;

    public ServerTransport(JsonSerializerOptions jsonOptions)
    {
        _jsonOptions = jsonOptions;
        // System certificate validation stays on: a self-signed certificate must be trusted in Windows first.
        _httpClient = new HttpClient(CreateHandler())
        {
            Timeout = Timeout.InfiniteTimeSpan,
        };
    }

    public static SocketsHttpHandler CreateHandler() => new()
    {
        ConnectTimeout = ConnectTimeout,
        PooledConnectionLifetime = TimeSpan.FromMinutes(5),
        AutomaticDecompression = DecompressionMethods.GZip | DecompressionMethods.Deflate | DecompressionMethods.Brotli,
        AllowAutoRedirect = false,
    };

    /// <summary>Gets a new session with the saved account. Null means there is no saved account to use.</summary>
    public Func<CancellationToken, Task>? SignInAgain { get; set; }

    public event EventHandler<ServerLinkChangedEventArgs>? LinkChanged;

    public event EventHandler? SessionExpired;

    /// <summary>Call after a successful sign-in, so queued requests use the new session.</summary>
    public void SessionRenewed()
    {
        Interlocked.Increment(ref _sessionGeneration);
        Volatile.Write(ref _loginRejected, false);
    }

    public async Task<T> SendJsonAsync<T>(
        Func<HttpRequestMessage> createRequest,
        CancellationToken cancellationToken,
        TimeSpan? timeout = null,
        bool allowSignIn = true)
    {
        using var scope = new RequestScope(timeout ?? DefaultTimeout, cancellationToken);
        using var response = await SendAsync(createRequest, scope, HttpCompletionOption.ResponseContentRead, allowSignIn);
        var endpoint = response.RequestMessage?.RequestUri;
        try
        {
            var result = await response.Content.ReadFromJsonAsync<T>(_jsonOptions, scope.Token);
            return result ?? throw MediaServerException.BadResponse(endpoint);
        }
        catch (Exception ex) when (ex is JsonException or NotSupportedException)
        {
            throw MediaServerException.BadResponse(endpoint, ex);
        }
    }

    public async Task SendAsync(Func<HttpRequestMessage> createRequest, CancellationToken cancellationToken, TimeSpan? timeout = null)
    {
        using var scope = new RequestScope(timeout ?? DefaultTimeout, cancellationToken);
        using var response = await SendAsync(createRequest, scope, HttpCompletionOption.ResponseContentRead, allowSignIn: true);
    }

    /// <summary>Streams a response into a file. The file only appears once the download is complete.</summary>
    public async Task DownloadAsync(
        Func<HttpRequestMessage> createRequest,
        string destinationPath,
        CancellationToken cancellationToken,
        TimeSpan? timeout = null)
    {
        using var scope = new RequestScope(timeout ?? DefaultTimeout, cancellationToken);
        using var response = await SendAsync(createRequest, scope, HttpCompletionOption.ResponseHeadersRead, allowSignIn: true);
        var endpoint = response.RequestMessage?.RequestUri;
        var partialPath = $"{destinationPath}.{Guid.NewGuid():N}.part";
        try
        {
            await using (var destination = File.Create(partialPath))
            {
                try
                {
                    await response.Content.CopyToAsync(destination, scope.Token);
                }
                catch (Exception ex) when (ex is HttpRequestException or HttpIOException)
                {
                    throw Lost(new MediaServerException(
                        ServerErrorKind.Unreachable,
                        "下载到一半连接断了，没有留下不完整的文件。请再试一次。",
                        innerException: ex));
                }
                catch (OperationCanceledException ex) when (scope.TimedOut)
                {
                    throw Lost(MediaServerException.TimedOut(endpoint, ex));
                }
            }

            File.Move(partialPath, destinationPath, overwrite: true);
        }
        finally
        {
            File.Delete(partialPath);
        }
    }

    private async Task<HttpResponseMessage> SendAsync(
        Func<HttpRequestMessage> createRequest,
        RequestScope scope,
        HttpCompletionOption completion,
        bool allowSignIn)
    {
        var generation = Volatile.Read(ref _sessionGeneration);
        try
        {
            return await SendOnceAsync(createRequest, scope, completion);
        }
        catch (MediaServerException ex) when (ex.Kind == ServerErrorKind.Unauthorized && allowSignIn)
        {
            if (!await TrySignInAgainAsync(generation, scope.Token))
            {
                SessionExpired?.Invoke(this, EventArgs.Empty);
                throw;
            }
        }

        try
        {
            return await SendOnceAsync(createRequest, scope, completion);
        }
        catch (MediaServerException ex) when (ex.Kind == ServerErrorKind.Unauthorized)
        {
            SessionExpired?.Invoke(this, EventArgs.Empty);
            throw;
        }
    }

    private async Task<bool> TrySignInAgainAsync(int generation, CancellationToken cancellationToken)
    {
        await _loginLock.WaitAsync(cancellationToken);
        try
        {
            if (generation != Volatile.Read(ref _sessionGeneration))
            {
                return true;
            }

            // A wrong password is only tried once: servers lock the address out after repeated failures.
            if (SignInAgain is null || Volatile.Read(ref _loginRejected))
            {
                return false;
            }

            try
            {
                await SignInAgain(cancellationToken);
                return true;
            }
            catch (MediaServerException ex) when (ex.Kind is ServerErrorKind.Unauthorized or ServerErrorKind.Conflict or ServerErrorKind.Forbidden)
            {
                Volatile.Write(ref _loginRejected, true);
                return false;
            }
        }
        finally
        {
            _loginLock.Release();
        }
    }

    private async Task<HttpResponseMessage> SendOnceAsync(
        Func<HttpRequestMessage> createRequest,
        RequestScope scope,
        HttpCompletionOption completion)
    {
        using var request = createRequest();
        var endpoint = request.RequestUri;
        HttpResponseMessage response;
        try
        {
            response = await _httpClient.SendAsync(request, completion, scope.Token);
        }
        catch (HttpRequestException ex)
        {
            throw Lost(MediaServerException.FromTransport(ex, endpoint));
        }
        catch (OperationCanceledException ex) when (!scope.CancelledByCaller)
        {
            throw Lost(MediaServerException.TimedOut(endpoint, ex));
        }

        if (response.IsSuccessStatusCode)
        {
            Found();
            return response;
        }

        using (response)
        {
            // A proxy answers these while the server behind it is down.
            if (response.StatusCode is HttpStatusCode.BadGateway or HttpStatusCode.GatewayTimeout)
            {
                throw Lost(new MediaServerException(
                    ServerErrorKind.Unreachable,
                    $"反向代理连不上后面的服务器（HTTP {(int)response.StatusCode}）。请确认服务器已经启动。",
                    response.StatusCode));
            }

            Found();
            if ((int)response.StatusCode is >= 300 and < 400)
            {
                throw new MediaServerException(
                    ServerErrorKind.BadResponse,
                    "服务器要求换一个地址访问。请在“设置 → 服务器”里修改这台服务器，重新测试连接。",
                    response.StatusCode);
            }

            var body = await ReadBodyAsync(response, scope.Token);
            throw MediaServerException.FromStatus(response.StatusCode, body, ReadRetryAfter(response));
        }
    }

    internal static TimeSpan? ReadRetryAfter(HttpResponseMessage response)
    {
        var header = response.Headers.RetryAfter;
        return header?.Delta ?? (header?.Date is { } date ? date - DateTimeOffset.UtcNow : null);
    }

    private static async Task<string> ReadBodyAsync(HttpResponseMessage response, CancellationToken cancellationToken)
    {
        try
        {
            return await response.Content.ReadAsStringAsync(cancellationToken);
        }
        catch (Exception ex) when (ex is HttpRequestException or IOException or OperationCanceledException)
        {
            return "";
        }
    }

    private MediaServerException Lost(MediaServerException error)
    {
        _offline = true;
        LinkChanged?.Invoke(this, new ServerLinkChangedEventArgs(IsConnected: false, error.Message));
        return error;
    }

    private void Found()
    {
        if (!_offline)
        {
            return;
        }

        _offline = false;
        LinkChanged?.Invoke(this, new ServerLinkChangedEventArgs(IsConnected: true, ""));
    }

    public void Dispose()
    {
        _httpClient.Dispose();
    }

    private sealed class RequestScope : IDisposable
    {
        private readonly CancellationTokenSource _timeout;
        private readonly CancellationTokenSource _linked;
        private readonly CancellationToken _caller;

        public RequestScope(TimeSpan timeout, CancellationToken caller)
        {
            _caller = caller;
            _timeout = new CancellationTokenSource(timeout);
            _linked = CancellationTokenSource.CreateLinkedTokenSource(_timeout.Token, caller);
        }

        public CancellationToken Token => _linked.Token;
        public bool TimedOut => _timeout.IsCancellationRequested && !CancelledByCaller;
        public bool CancelledByCaller => _caller.IsCancellationRequested;

        public void Dispose()
        {
            _linked.Dispose();
            _timeout.Dispose();
        }
    }
}

public sealed record ServerLinkChangedEventArgs(bool IsConnected, string Message);
