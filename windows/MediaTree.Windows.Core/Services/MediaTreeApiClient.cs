using System;
using System.Collections.Generic;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace MediaTree.Windows.Services;

public sealed partial class MediaTreeApiClient : IMediaApiClient
{
    private readonly ServerTransport _transport;
    private readonly JsonSerializerOptions _jsonOptions = new()
    {
        PropertyNameCaseInsensitive = true,
    };
    private string _token = "";
    private string _mediaToken = "";
    private long _mediaTokenExpiresAt;

    public MediaTreeApiClient(Uri backendUri)
    {
        BackendUri = backendUri ?? throw new ArgumentNullException(nameof(backendUri));
        _transport = new ServerTransport(_jsonOptions);
    }

    public Uri BackendUri { get; }

    public event EventHandler<ServerLinkChangedEventArgs>? LinkChanged
    {
        add => _transport.LinkChanged += value;
        remove => _transport.LinkChanged -= value;
    }

    public event EventHandler? SessionExpired
    {
        add => _transport.SessionExpired += value;
        remove => _transport.SessionExpired -= value;
    }

    public void SetBearerToken(string token)
    {
        _token = token ?? "";
        ForgetMediaToken();
        _transport.SessionRenewed();
    }

    public void UseAccount(MediaSourceCredentials credentials)
    {
        ArgumentNullException.ThrowIfNull(credentials);
        _transport.SignInAgain = async cancellationToken =>
        {
            var response = await LoginAsync(credentials.Username, credentials.Secret, cancellationToken);
            SetBearerToken(response.Token);
        };
    }

    private Task<T> GetAsync<T>(string path, CancellationToken cancellationToken, TimeSpan? timeout = null)
        => _transport.SendJsonAsync<T>(() => CreateRequest(HttpMethod.Get, path), cancellationToken, timeout);

    private Task<T> PostJsonAsync<T>(string path, object body, CancellationToken cancellationToken, TimeSpan? timeout = null)
        => _transport.SendJsonAsync<T>(() => CreateJsonRequest(HttpMethod.Post, path, body), cancellationToken, timeout);

    private Task<T> PutJsonAsync<T>(string path, object body, CancellationToken cancellationToken)
        => _transport.SendJsonAsync<T>(() => CreateJsonRequest(HttpMethod.Put, path, body), cancellationToken);

    private Task<T> DeleteAsync<T>(string path, CancellationToken cancellationToken)
        => _transport.SendJsonAsync<T>(() => CreateRequest(HttpMethod.Delete, path), cancellationToken);

    private Task<T> SendSignInAsync<T>(string path, object body, CancellationToken cancellationToken)
        => _transport.SendJsonAsync<T>(() => CreateJsonRequest(HttpMethod.Post, path, body, authorized: false), cancellationToken, allowSignIn: false);

    private static string NormalizeTmdbAccessToken(string accessToken)
    {
        var value = (accessToken ?? "").Trim();
        return value.StartsWith("Bearer ", StringComparison.OrdinalIgnoreCase) ? value[7..].Trim() : value;
    }

    private static string NormalizeManualScraper(string scraper)
    {
        var value = (scraper ?? "").Trim().ToLowerInvariant();
        return value switch
        {
            "tmdb" => "tmdb_movie",
            "auto" or "tmdb_movie" or "tmdb_tv" or "tmdb_collection" or "bangumi" or "javdatabase" => value,
            _ => "auto",
        };
    }

    private static void PutIfNotNull(Dictionary<string, object?> body, string key, string value)
    {
        if (!string.IsNullOrWhiteSpace(value))
        {
            body[key] = value.Trim();
        }
    }

    private HttpRequestMessage CreateJsonRequest(HttpMethod method, string path, object body, bool authorized = true)
    {
        var request = CreateRequest(method, path, authorized);
        request.Content = JsonContent.Create(body, body.GetType(), options: _jsonOptions);
        return request;
    }

    private HttpRequestMessage CreateRequest(HttpMethod method, string path, bool authorized = true)
    {
        var request = new HttpRequestMessage(method, new Uri(BackendUri, $"api/{path.TrimStart('/')}"));
        if (authorized && !string.IsNullOrWhiteSpace(_token))
        {
            request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", _token);
        }

        return request;
    }

    public void Dispose()
    {
        _transport.Dispose();
    }
}
