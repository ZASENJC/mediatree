using System;
using System.Collections.Generic;
using System.Linq;
using System.Net.Http;
using System.Net.Http.Json;
using System.Reflection;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;
using System.Threading.Tasks;

namespace MediaTree.Windows.Services;

public sealed record ClientUpdate(string CurrentVersion, string LatestVersion, string PageUrl, bool HasUpdate);

/// <summary>
/// Looks for a newer build of this Windows program. The connected server has its own version and its own
/// update channel (<see cref="UpdateService"/>); most releases carry no Windows files at all.
/// </summary>
public sealed class ClientUpdateService : IDisposable
{
    public const string ReleasesPage = "https://github.com/ZASENJC/mediatree/releases";
    private const string AssetPrefix = "MediaTree-Windows-";
    private static readonly Uri DefaultFeed = new("https://api.github.com/repos/ZASENJC/mediatree/releases?per_page=50");
    private readonly HttpClient _httpClient = new() { Timeout = TimeSpan.FromSeconds(20) };
    private readonly Uri _feed;

    public ClientUpdateService(Uri? feed = null)
    {
        _feed = feed ?? DefaultFeed;
        _httpClient.DefaultRequestHeaders.UserAgent.ParseAdd("MediaTree-Windows");
        _httpClient.DefaultRequestHeaders.Accept.ParseAdd("application/vnd.github+json");
    }

    /// <summary>The build script stamps the release version; a developer build has none.</summary>
    public static string CurrentVersion(Assembly program)
    {
        var version = program.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion ?? "";
        var end = version.IndexOf('+');
        version = end >= 0 ? version[..end] : version;
        return version is "" or "1.0.0" ? "开发版" : version;
    }

    public async Task<ClientUpdate> CheckAsync(string currentVersion, CancellationToken cancellationToken = default)
    {
        List<Release> releases;
        try
        {
            releases = await _httpClient.GetFromJsonAsync<List<Release>>(_feed, cancellationToken) ?? [];
        }
        catch (Exception ex) when (ex is HttpRequestException or JsonException
            || (ex is OperationCanceledException && !cancellationToken.IsCancellationRequested))
        {
            throw new MediaServerException(ServerErrorKind.Unreachable, "连不上 GitHub，暂时查不到新版本。可以稍后再试，或直接打开下载页面。", innerException: ex);
        }

        var latest = releases
            .Where(release => !release.Draft && !release.Prerelease)
            .Where(release => release.Assets.Exists(asset => asset.Name.StartsWith(AssetPrefix, StringComparison.OrdinalIgnoreCase)))
            .Where(release => AppVersion.TryParse(release.TagName, out _))
            .OrderByDescending(release => AppVersion.TryParse(release.TagName, out var version) ? version : new Version(0, 0))
            .FirstOrDefault();
        return latest is null
            ? new ClientUpdate(currentVersion, "", ReleasesPage, HasUpdate: false)
            : new ClientUpdate(currentVersion, latest.TagName, PageFor(latest), AppVersion.IsOlder(currentVersion, latest.TagName));
    }

    /// <summary>The address is handed to the shell to open, so only accept this project's own pages.</summary>
    private static string PageFor(Release release)
        => release.HtmlUrl.StartsWith(ReleasesPage + "/", StringComparison.Ordinal) ? release.HtmlUrl : ReleasesPage;

    public void Dispose()
    {
        _httpClient.Dispose();
    }

    private sealed class Release
    {
        [JsonPropertyName("tag_name")]
        public string TagName { get; set; } = "";

        [JsonPropertyName("html_url")]
        public string HtmlUrl { get; set; } = "";

        [JsonPropertyName("draft")]
        public bool Draft { get; set; }

        [JsonPropertyName("prerelease")]
        public bool Prerelease { get; set; }

        [JsonPropertyName("assets")]
        public List<Asset> Assets { get; set; } = [];
    }

    private sealed class Asset
    {
        [JsonPropertyName("name")]
        public string Name { get; set; } = "";
    }
}
