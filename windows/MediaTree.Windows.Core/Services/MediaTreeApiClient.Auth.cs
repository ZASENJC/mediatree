using System.Net.Http;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Models;

namespace MediaTree.Windows.Services;

public sealed partial class MediaTreeApiClient
{
    public Task<AuthStatusDto> GetAuthStatusAsync(CancellationToken cancellationToken = default)
        => GetAsync<AuthStatusDto>("/auth/status", cancellationToken);

    public async Task<AuthResponseDto> LoginAsync(string username, string password, CancellationToken cancellationToken = default)
    {
        try
        {
            return await SendSignInAsync<AuthResponseDto>("/auth/login", new { username, password }, cancellationToken);
        }
        catch (MediaServerException ex) when (ex.Kind == ServerErrorKind.Unauthorized)
        {
            throw new MediaServerException(ex.Kind, "用户名或密码不正确。", ex.StatusCode, ex.Detail);
        }
    }

    public Task<AuthResponseDto> SetupAuthAsync(string username, string password, CancellationToken cancellationToken = default)
        => SendSignInAsync<AuthResponseDto>("/auth/setup", new { username, password }, cancellationToken);

    public Task ChangePasswordAsync(
        string oldUsername,
        string oldPassword,
        string newUsername,
        string newPassword,
        CancellationToken cancellationToken = default)
        => _transport.SendJsonAsync<JsonElement>(() => CreateJsonRequest(HttpMethod.Post, "/auth/change-password", new
        {
            old_username = oldUsername,
            old_password = oldPassword,
            new_username = newUsername,
            new_password = newPassword,
        }), cancellationToken, allowSignIn: false);
}
