using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Models;

namespace MediaTree.Windows.Services;

public sealed class LibraryService
{
    private static readonly TimeSpan ScanAcceptedWait = TimeSpan.FromSeconds(2);
    private readonly IMediaApiClient _api;

    public event EventHandler? LibrariesChanged;

    public LibraryService(IMediaApiClient api)
    {
        _api = api;
    }

    public Task<SetupStatusDto> GetSetupStatusAsync(CancellationToken cancellationToken = default)
        => _api.GetSetupStatusAsync(cancellationToken);

    /// <summary>Saves the first-run choices. The server starts scanning by itself afterwards.</summary>
    public async Task SaveSetupAsync(IReadOnlyList<LibrarySetupDto> libraries, string tmdbAccessToken, CancellationToken cancellationToken = default)
    {
        await _api.SaveSetupAsync(libraries, tmdbAccessToken, cancellationToken);
        NotifyLibrariesChanged();
    }

    public Task<MediaRootsResponseDto> GetMediaRootsAsync(CancellationToken cancellationToken = default)
        => _api.GetMediaRootsAsync(cancellationToken);

    public Task<List<LibrarySettingDto>> GetLibrarySettingsAsync(CancellationToken cancellationToken = default)
        => _api.GetLibrarySettingsAsync(cancellationToken);

    public Task SaveLibrarySettingAsync(LibrarySettingDto setting, CancellationToken cancellationToken = default)
        => _api.SaveLibrarySettingAsync(setting, cancellationToken);

    public Task SetLibraryPasswordAsync(string mediaRoot, string password, CancellationToken cancellationToken = default)
        => _api.SetLibraryPasswordAsync(mediaRoot, password, cancellationToken);

    public Task<FoldersResponseDto> GetFoldersAsync(string mediaRoot = "", CancellationToken cancellationToken = default)
        => _api.GetFoldersAsync(mediaRoot, cancellationToken);

    public Task<ScanStatusDto> GetScanStatusAsync(string mediaRoot, CancellationToken cancellationToken = default)
        => _api.GetScanStatusAsync(mediaRoot, cancellationToken);

    public Task<ScanLogDto> GetScanLogAsync(string mediaRoot, int lines = 80, CancellationToken cancellationToken = default)
        => _api.GetScanLogAsync(mediaRoot, lines, cancellationToken);

    /// <summary>
    /// Starts a scan and returns once the server has accepted it. Newer servers answer at once; older ones keep the
    /// request open until the scan is over, so that request is left running and progress comes from the status endpoint.
    /// </summary>
    public async Task StartScanAsync(string mediaRoot, CancellationToken cancellationToken = default)
    {
        var scan = _api.ScanAsync(mediaRoot, CancellationToken.None);
        if (await Task.WhenAny(scan, Task.Delay(ScanAcceptedWait, cancellationToken)) == scan)
        {
            await scan;
            return;
        }

        _ = scan.ContinueWith(
            finished => ShellLogger.Error(finished.Exception!.GetBaseException(), "The scan request ended early; the status endpoint still has the result."),
            CancellationToken.None,
            TaskContinuationOptions.OnlyOnFaulted,
            TaskScheduler.Default);
        cancellationToken.ThrowIfCancellationRequested();
    }

    public Task ClearLibraryAsync(string mediaRoot, CancellationToken cancellationToken = default)
        => _api.ClearLibraryAsync(mediaRoot, cancellationToken);

    /// <summary>Compares library paths as the server sees them: Linux paths, so letter case matters.</summary>
    public static bool RootsMatch(string? left, string? right)
        => string.Equals(TrimRoot(left), TrimRoot(right), StringComparison.Ordinal);

    public void NotifyLibrariesChanged()
        => LibrariesChanged?.Invoke(this, EventArgs.Empty);

    private static string TrimRoot(string? path)
    {
        var value = (path ?? "").Trim();
        var trimmed = value.TrimEnd('/', '\\');
        return trimmed.Length == 0 ? value : trimmed;
    }
}
