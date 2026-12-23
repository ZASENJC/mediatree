using System;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Providers;

namespace MediaTree.Windows.Services;

/// <summary>
/// The server in use. Pages subscribe here once and keep getting the right events after switching servers.
/// Events arrive on worker threads.
/// </summary>
public sealed class ServerSession : IDisposable
{
    public MediaProvider? Active { get; private set; }

    /// <summary>The saved record behind <see cref="Active"/>.</summary>
    public MediaSourceProfileRecord? Source { get; private set; }

    public event EventHandler<ServerLinkChangedEventArgs>? LinkChanged;

    public event EventHandler? SessionExpired;

    public void Activate(MediaSourceProfileRecord source, MediaProvider provider)
    {
        ArgumentNullException.ThrowIfNull(source);
        ArgumentNullException.ThrowIfNull(provider);
        var previous = Active?.Services.Api;
        var next = provider.Services.Api;
        Source = source;
        Active = provider;
        if (ReferenceEquals(previous, next))
        {
            return;
        }

        next.LinkChanged += OnLinkChanged;
        next.SessionExpired += OnSessionExpired;
        Release(previous);
    }

    /// <summary>Connects with the saved account, then switches. On failure the current server stays in use.</summary>
    public async Task ConnectAsync(MediaSourceProfileRecord source, CancellationToken cancellationToken = default)
        => Activate(source, await MediaProviderFactory.ConnectAsync(source, cancellationToken));

    /// <summary>Signs in to the current server again and remembers the account.</summary>
    public async Task SignInAsync(string username, string password, CancellationToken cancellationToken = default)
    {
        var source = Source ?? throw new InvalidOperationException("No server is active.");
        var api = Active!.Services.Api;
        var response = await api.LoginAsync(username, password, cancellationToken);
        Remember(source, new MediaSourceCredentials(username, password), api, response.Token);
    }

    /// <summary>Changes the account on the server itself. Other devices have to sign in again with the new one.</summary>
    public async Task ChangeAccountAsync(string currentPassword, string newUsername, string newPassword, CancellationToken cancellationToken = default)
    {
        var source = Source ?? throw new InvalidOperationException("No server is active.");
        var api = Active!.Services.Api;
        var current = MediaSourceCredentialStore.Load(source.Id)
            ?? throw new MediaServerException(ServerErrorKind.Unauthorized, "这台电脑没有保存当前账号，请先重新登录。");
        // Keep the current name when only the password changes.
        var username = string.IsNullOrWhiteSpace(newUsername) ? current.Username : newUsername.Trim();
        var password = currentPassword.Length > 0 ? currentPassword : current.Secret;
        // Sign in first: it proves the current password and gives the change a fresh session.
        api.SetBearerToken((await api.LoginAsync(current.Username, password, cancellationToken)).Token);
        await api.ChangePasswordAsync(current.Username, password, username, newPassword, cancellationToken);
        var response = await api.LoginAsync(username, newPassword, cancellationToken);
        Remember(source, new MediaSourceCredentials(username, newPassword), api, response.Token);
    }

    /// <summary>Leaves the current server, for example because it was the last one and has been removed.</summary>
    public void Close()
    {
        var previous = Active?.Services.Api;
        Active = null;
        Source = null;
        Release(previous);
    }

    private static void Remember(MediaSourceProfileRecord source, MediaSourceCredentials credentials, IMediaApiClient api, string token)
    {
        api.UseAccount(credentials);
        api.SetBearerToken(token);
        MediaSourceCredentialStore.Save(source.Id, credentials);
    }

    private void Release(IMediaApiClient? api)
    {
        if (api is null)
        {
            return;
        }

        api.LinkChanged -= OnLinkChanged;
        api.SessionExpired -= OnSessionExpired;
        api.Dispose();
    }

    private void OnLinkChanged(object? sender, ServerLinkChangedEventArgs args)
        => LinkChanged?.Invoke(this, args);

    private void OnSessionExpired(object? sender, EventArgs args)
        => SessionExpired?.Invoke(this, args);

    public void Dispose()
    {
        Close();
    }
}
