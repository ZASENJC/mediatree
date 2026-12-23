using System;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Models;
using MediaTree.Windows.Providers;

namespace MediaTree.Windows.Services;

/// <summary>What the user typed. A blank password while editing means "keep the saved one".</summary>
public sealed record ServerForm(MediaSourceKind Kind, string Name, string Address, string Username, string Password)
{
    public override string ToString() => $"{Kind} {Address}";
}

/// <param name="Saved">Null when nothing was saved; <paramref name="Result"/> then says why.</param>
public sealed record ServerSaveResult(ConnectionTestResult Result, MediaSourceProfileRecord? Saved);

/// <summary>Adds or edits one saved server. A server is only saved after it has answered with a working account.</summary>
public sealed class ServerEditor : IDisposable
{
    private readonly ServerConnectionTester _tester = new();
    private readonly string? _serversFile;
    private readonly string _accountsFile;

    public ServerEditor(MediaSourceProfileRecord? editing = null, string? serversFile = null, string? accountsFile = null)
    {
        Editing = editing;
        _serversFile = serversFile;
        _accountsFile = accountsFile ?? MediaSourceCredentialStore.DefaultFilePath;
        SavedAccount = editing is null ? null : MediaSourceCredentialStore.Load(editing.Id, _accountsFile);
    }

    public MediaSourceProfileRecord? Editing { get; }

    public MediaSourceCredentials? SavedAccount { get; }

    public Task<ConnectionTestResult> TestAsync(ServerForm form, CancellationToken cancellationToken = default)
        => _tester.TestAsync(form.Kind, form.Address, form.Username, PasswordOf(form), cancellationToken);

    public async Task<ServerSaveResult> SaveAsync(ServerForm form, CancellationToken cancellationToken = default)
    {
        // Renaming must also work while the server is switched off.
        if (Editing is not null
            && form.Address.Trim() == Editing.Endpoint
            && form.Password.Length == 0
            && form.Username.Trim() == SavedAccount?.Username)
        {
            return Store(form, new ConnectionTestResult(ConnectionOutcome.Connected, "已保存。", new Uri(Editing.Endpoint)));
        }

        var result = await TestAsync(form, cancellationToken);
        return result.Succeeded ? Store(form, result) : new ServerSaveResult(result, null);
    }

    /// <summary>Creates the administrator on a brand-new server and saves the server with that account.</summary>
    public async Task<ServerSaveResult> CreateAdminAsync(ServerForm form, CancellationToken cancellationToken = default)
    {
        // The address may have been edited since the test that offered this.
        var test = await TestAsync(form, cancellationToken);
        if (test.Outcome != ConnectionOutcome.NeedsAdmin)
        {
            return test.Succeeded ? Store(form, test) : new ServerSaveResult(test, null);
        }

        var result = await _tester.CreateAdminAsync(test.Endpoint!, form.Username, form.Password, cancellationToken);
        return result.Succeeded ? Store(form, result) : new ServerSaveResult(result, null);
    }

    private ServerSaveResult Store(ServerForm form, ConnectionTestResult result)
    {
        var endpoint = result.Endpoint!;
        var name = form.Name.Trim();
        try
        {
            var saved = MediaSourceProfileStore.Save(
                form.Kind,
                name.Length > 0 ? name : endpoint.IsDefaultPort ? endpoint.Host : $"{endpoint.Host}:{endpoint.Port}",
                endpoint,
                Editing?.Id,
                _serversFile);
            MediaSourceCredentialStore.Save(saved.Id, new MediaSourceCredentials(form.Username.Trim(), PasswordOf(form)), _accountsFile);
            return new ServerSaveResult(result, saved);
        }
        catch (InvalidOperationException ex)
        {
            return new ServerSaveResult(result with { Outcome = ConnectionOutcome.InvalidAddress, Message = ex.Message }, null);
        }
    }

    private string PasswordOf(ServerForm form)
        => form.Password.Length == 0 && SavedAccount is not null && form.Username.Trim() == SavedAccount.Username
            ? SavedAccount.Secret
            : form.Password;

    public void Dispose()
    {
        _tester.Dispose();
    }
}
