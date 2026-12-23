using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Models;

namespace MediaTree.Windows.Services;

public sealed partial class MediaTreeApiClient
{
    public Task<ConfigDto> GetConfigAsync(CancellationToken cancellationToken = default)
        => GetAsync<ConfigDto>("/config", cancellationToken);

    public Task SaveTmdbConfigAsync(string accessToken, CancellationToken cancellationToken = default)
        => PostJsonAsync<JsonElement>("/config", new { tmdb_access_token = NormalizeTmdbAccessToken(accessToken) }, cancellationToken);

    public Task SaveUpdateCheckAsync(bool enabled, int intervalHours, CancellationToken cancellationToken = default)
        => PostJsonAsync<JsonElement>("/config", new
        {
            update_check_enabled = enabled,
            update_check_interval_hours = intervalHours,
        }, cancellationToken);
}
