using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Interop;

namespace MediaTree.Windows.Services;

public sealed class LibMpvPlayerService : IMpvPlayerService
{
    private readonly object _sync = new();
    /// <summary>Held while events are read, and while the player is taken down.</summary>
    private readonly object _pollLock = new();
    private IReadOnlyList<ExternalSubtitle> _waitingSubtitles = [];
    private bool _fileLoaded;
    private IntPtr _handle;
    private Timer? _pollTimer;
    private bool _disposed;
    private double _compositionWidth;
    private double _compositionHeight;
    private PlayerStateSnapshot _currentState = new(0, 0, true);

    public event EventHandler<IntPtr>? DisplaySwapchainChanged;
    public event EventHandler<PlayerStateSnapshot>? StateChanged;
    public event EventHandler<PlaybackEndReason>? PlaybackEnded;

    public PlayerStateSnapshot CurrentState
    {
        get
        {
            lock (_sync)
            {
                return _currentState;
            }
        }
    }

    public Task LoadAsync(MediaPlaybackSource source, string title, double startPosition = 0, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(source);
        EnsureInitialized();
        lock (_sync)
        {
            _fileLoaded = false;
            _waitingSubtitles = [];
        }

        ApplyCompositionSize();
        ApplyHttpHeaders(source.Headers);
        ApplyTrustedRoots(source.Uri);
        // Without a title mpv falls back to the address, and the address carries the media token.
        MpvNative.SetOption(_handle, "force-media-title", title);
        MpvNative.SetOption(_handle, "start", startPosition > 0 ? startPosition.ToString("0.###", CultureInfo.InvariantCulture) : "none");
        MpvNative.SetOption(_handle, "pause", "no");
        MpvNative.Command(_handle, "loadfile", source.Uri);
        UpdateSwapchain();
        return Task.CompletedTask;
    }

    public void AddExternalSubtitles(IReadOnlyList<ExternalSubtitle> subtitles)
    {
        lock (_sync)
        {
            if (!_fileLoaded)
            {
                _waitingSubtitles = subtitles;
                return;
            }
        }

        AddToPlayer(subtitles);
    }

    public Task PlayPauseAsync(CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(_handle, "cycle", "pause");
        PollState();
        return Task.CompletedTask;
    }

    public Task SeekAsync(double seconds, CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(_handle, "seek", seconds.ToString(CultureInfo.InvariantCulture), "absolute");
        PollState();
        return Task.CompletedTask;
    }

    public Task SetVolumeAsync(double volume, CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(_handle, "set", "volume", Math.Clamp(volume, 0, 100).ToString(CultureInfo.InvariantCulture));
        PollState();
        return Task.CompletedTask;
    }

    public Task SetSpeedAsync(double speed, CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(_handle, "set", "speed", Math.Clamp(speed, 0.25, 4).ToString(CultureInfo.InvariantCulture));
        PollState();
        return Task.CompletedTask;
    }

    public Task SelectSubtitleAsync(int subtitleId, CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(_handle, "set", "sid", subtitleId <= 0 ? "no" : subtitleId.ToString(CultureInfo.InvariantCulture));
        PollState();
        return Task.CompletedTask;
    }

    public Task SelectAudioAsync(int audioId, CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(_handle, "set", "aid", audioId <= 0 ? "auto" : audioId.ToString(CultureInfo.InvariantCulture));
        PollState();
        return Task.CompletedTask;
    }

    public Task ShowTextAsync(string text, int durationMilliseconds = 1200, CancellationToken cancellationToken = default)
    {
        EnsureInitialized();
        MpvNative.Command(
            _handle,
            "show-text",
            text,
            Math.Clamp(durationMilliseconds, 250, 5000).ToString(CultureInfo.InvariantCulture));
        return Task.CompletedTask;
    }

    public Task StopAsync(CancellationToken cancellationToken = default)
    {
        if (_handle != IntPtr.Zero)
        {
            MpvNative.Command(_handle, "stop");
            PollState();
        }

        return Task.CompletedTask;
    }

    public void UpdateCompositionSize(double width, double height)
    {
        if (width <= 0 || height <= 0)
        {
            return;
        }

        lock (_sync)
        {
            _compositionWidth = width;
            _compositionHeight = height;
        }

        ApplyCompositionSize();
    }

    private void EnsureInitialized()
    {
        if (_disposed)
        {
            throw new ObjectDisposedException(nameof(LibMpvPlayerService));
        }

        if (_handle != IntPtr.Zero)
        {
            return;
        }

        _handle = MpvNative.Create();
        MpvNative.InitializeForD3D11Composition(_handle);
        ApplyCompositionSize();
        _pollTimer = new Timer(_ => PollState(), null, TimeSpan.Zero, TimeSpan.FromMilliseconds(750));
    }

    private void ApplyCompositionSize()
    {
        if (_handle == IntPtr.Zero)
        {
            return;
        }

        double width;
        double height;
        lock (_sync)
        {
            width = _compositionWidth;
            height = _compositionHeight;
        }

        MpvNative.SetD3D11CompositionSize(_handle, width, height);
    }

    private void ApplyTrustedRoots(string uri)
    {
        if (!uri.StartsWith("https:", StringComparison.OrdinalIgnoreCase))
        {
            return;
        }

        // Written again for each video, so a certificate the user has just installed counts.
        var bundle = Path.Combine(AppPaths.WindowsStateDirectory, "trusted-roots.pem");
        TrustedRoots.WriteBundle(bundle);
        MpvNative.SetOption(_handle, "tls-ca-file", bundle);
    }

    private void AddToPlayer(IReadOnlyList<ExternalSubtitle> subtitles)
    {
        if (_handle == IntPtr.Zero)
        {
            return;
        }

        foreach (var subtitle in subtitles)
        {
            MpvNative.CommandAsync(
                _handle,
                "sub-add",
                subtitle.Uri,
                subtitle.Selected ? "select" : "auto",
                subtitle.Title,
                subtitle.Language);
        }
    }

    private void ApplyHttpHeaders(IReadOnlyDictionary<string, string> headers)
    {
        if (_handle == IntPtr.Zero)
        {
            return;
        }

        var fields = headers
            .Where(item => !string.IsNullOrWhiteSpace(item.Key) && !string.IsNullOrWhiteSpace(item.Value))
            .Select(item => EscapeMpvListValue($"{item.Key}: {item.Value}"));
        MpvNative.SetOption(_handle, "http-header-fields", string.Join(",", fields));
    }

    private static string EscapeMpvListValue(string value)
        => value.Replace("\\", "\\\\", StringComparison.Ordinal).Replace(",", "\\,", StringComparison.Ordinal);

    private void PollState()
    {
        // The timer and the page both end up here. Whoever comes second can skip: the state is being read already.
        if (!Monitor.TryEnter(_pollLock))
        {
            return;
        }

        try
        {
            if (_handle == IntPtr.Zero || _disposed)
            {
                return;
            }

            // Events first: once a video has ended, the player reports an idle state of 0/0.
            ReadEvents();
            var next = BuildSnapshot(_handle);
            lock (_sync)
            {
                _currentState = next;
            }

            StateChanged?.Invoke(this, next);
            UpdateSwapchain();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to poll libmpv state.");
        }
        finally
        {
            Monitor.Exit(_pollLock);
        }
    }

    private void ReadEvents()
    {
        for (var item = MpvNative.ReadEvent(_handle); item.EventId != MpvEvent.None; item = MpvNative.ReadEvent(_handle))
        {
            if (item.EventId == MpvEvent.FileLoaded)
            {
                IReadOnlyList<ExternalSubtitle> subtitles;
                lock (_sync)
                {
                    _fileLoaded = true;
                    subtitles = _waitingSubtitles;
                    _waitingSubtitles = [];
                }

                AddToPlayer(subtitles);
            }
            else if (item.EventId == MpvEvent.EndFile)
            {
                var end = MpvNative.ReadEndFile(item);
                if (end.Reason == MpvEndFile.Failed)
                {
                    ShellLogger.Error($"Playback stopped with mpv error {end.Error}.");
                }

                PlaybackEnded?.Invoke(this, end.Reason switch
                {
                    MpvEndFile.EndOfFile => PlaybackEndReason.EndOfStream,
                    MpvEndFile.Failed => PlaybackEndReason.Error,
                    _ => PlaybackEndReason.Stopped,
                });
            }
        }
    }

    private static PlayerStateSnapshot BuildSnapshot(IntPtr handle)
    {
        var speed = MpvNative.GetDouble(handle, "speed");
        if (speed <= 0)
        {
            speed = 1;
        }

        return new PlayerStateSnapshot(
            MpvNative.GetDouble(handle, "time-pos"),
            MpvNative.GetDouble(handle, "duration"),
            MpvNative.GetFlag(handle, "pause"),
            Math.Clamp(MpvNative.GetDouble(handle, "volume"), 0, 100),
            speed,
            ReadSelectedTrackId(handle, "sid"),
            ReadSelectedTrackId(handle, "aid"),
            ReadTracks(handle),
            MpvNative.GetFlag(handle, "paused-for-cache"));
    }

    private static IReadOnlyList<PlayerTrack> ReadTracks(IntPtr handle)
    {
        var count = (int)Math.Clamp(MpvNative.GetInt64(handle, "track-list/count"), 0, 256);
        if (count == 0)
        {
            return Array.Empty<PlayerTrack>();
        }

        var tracks = new List<PlayerTrack>(count);
        for (var index = 0; index < count; index++)
        {
            var prefix = $"track-list/{index}";
            var id = (int)MpvNative.GetInt64(handle, $"{prefix}/id");
            var type = MpvNative.GetString(handle, $"{prefix}/type");
            if (id <= 0 || string.IsNullOrWhiteSpace(type))
            {
                continue;
            }

            tracks.Add(new PlayerTrack(
                id,
                type,
                MpvNative.GetString(handle, $"{prefix}/title"),
                MpvNative.GetString(handle, $"{prefix}/lang"),
                MpvNative.GetString(handle, $"{prefix}/codec"),
                MpvNative.GetFlag(handle, $"{prefix}/external")));
        }

        return tracks;
    }

    private static int ReadSelectedTrackId(IntPtr handle, string propertyName)
    {
        var value = MpvNative.GetString(handle, propertyName);
        return int.TryParse(value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var id) ? id : 0;
    }

    private void UpdateSwapchain()
    {
        try
        {
            var swapchain = MpvNative.GetDisplaySwapchain(_handle);
            if (swapchain != IntPtr.Zero)
            {
                DisplaySwapchainChanged?.Invoke(this, swapchain);
            }
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to read libmpv display-swapchain.");
        }
    }

    /// <summary>Waits for mpv to let go of the network, which can take a while: call it off the UI thread.</summary>
    public void Dispose()
    {
        _pollTimer?.Dispose();
        lock (_pollLock)
        {
            if (_disposed)
            {
                return;
            }

            _disposed = true;
            var handle = _handle;
            _handle = IntPtr.Zero;
            MpvNative.Terminate(handle);
        }
    }
}
