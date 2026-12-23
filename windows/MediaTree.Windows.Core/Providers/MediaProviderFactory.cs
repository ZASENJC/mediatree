using System;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Providers.Jellyfin;
using MediaTree.Windows.Services;

namespace MediaTree.Windows.Providers;

public static class MediaProviderFactory
{
    /// <summary>Builds a provider without contacting the server.</summary>
    public static MediaProvider Create(MediaSourceProfile profile, MediaSourceCredentials credentials)
    {
        ArgumentNullException.ThrowIfNull(profile);
        ArgumentNullException.ThrowIfNull(credentials);

        IMediaApiClient api = profile.Kind switch
        {
            MediaSourceKind.RemoteMediaTree => new MediaTreeApiClient(profile.Endpoint),
            MediaSourceKind.Jellyfin or MediaSourceKind.Emby => new JellyfinCompatibleApiClient(profile.Endpoint, profile.Kind),
            _ => throw new NotSupportedException($"Media source kind {profile.Kind} is not supported."),
        };
        api.UseAccount(credentials);
        return new MediaProvider(profile, CreateMediaTreeServices(api));
    }

    /// <summary>Connects to a saved server with its saved account.</summary>
    public static Task<MediaProvider> ConnectAsync(MediaSourceProfileRecord source, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(source);
        var credentials = MediaSourceCredentialStore.Load(source.Id)
            ?? throw new MediaServerException(ServerErrorKind.Unauthorized, $"“{source.DisplayName}”还没有保存账号，请重新登录。");
        return ConnectAsync(new MediaSourceProfile(source.Kind, source.DisplayName, new Uri(source.Endpoint)), credentials, cancellationToken);
    }

    /// <summary>Builds a provider and signs in with the saved account.</summary>
    public static async Task<MediaProvider> ConnectAsync(
        MediaSourceProfile profile,
        MediaSourceCredentials credentials,
        CancellationToken cancellationToken = default)
    {
        var provider = Create(profile, credentials);
        var api = provider.Services.Api;
        try
        {
            var response = await api.LoginAsync(credentials.Username, credentials.Secret, cancellationToken);
            api.SetBearerToken(response.Token);
            return provider;
        }
        catch
        {
            api.Dispose();
            throw;
        }
    }

    public static MediaTreeServices CreateMediaTreeServices(IMediaApiClient api)
    {
        return new MediaTreeServices(
            api,
            new LibraryService(api),
            new MovieService(api),
            new UpdateService(api),
            new PlaybackProgressService(api));
    }
}
