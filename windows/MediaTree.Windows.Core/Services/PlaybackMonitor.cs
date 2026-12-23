using System;

namespace MediaTree.Windows.Services;

public enum PlaybackEndReason
{
    /// <summary>The player reached the end of what the server sent.</summary>
    EndOfStream,
    /// <summary>The app stopped the player or loaded something else.</summary>
    Stopped,
    Error,
}

public enum PlaybackEnd
{
    Finished,
    Interrupted,
    FailedToStart,
    Ignored,
}

/// <summary>
/// Follows one playback and answers the two questions a dropped connection raises:
/// did the video really end, and which position is safe to save or to resume from.
/// </summary>
public sealed class PlaybackMonitor
{
    private const double EndToleranceSeconds = 15;
    private const double EndToleranceRatio = 0.02;
    private bool _over;

    /// <summary>The last position seen while the video was really playing.</summary>
    public double LastPosition { get; private set; }

    public double Duration { get; private set; }

    public bool HasStarted { get; private set; }

    public void Begin(double startPosition)
    {
        LastPosition = Math.Max(0, startPosition);
        Duration = 0;
        HasStarted = false;
        _over = false;
    }

    public void Observe(double position, double duration)
    {
        // An idle or failed player reports 0/0. Taking that at face value would wipe the saved progress.
        if (_over || duration <= 0 || !double.IsFinite(position) || !double.IsFinite(duration))
        {
            return;
        }

        Duration = duration;
        if (position > 0)
        {
            LastPosition = position;
            HasStarted = true;
        }
    }

    public PlaybackEnd End(PlaybackEndReason reason)
    {
        if (_over || reason == PlaybackEndReason.Stopped)
        {
            return PlaybackEnd.Ignored;
        }

        _over = true;
        if (!HasStarted)
        {
            return PlaybackEnd.FailedToStart;
        }

        // Servers and proxies often just close the connection, which the player reports as a normal end.
        var tolerance = Math.Max(EndToleranceSeconds, Duration * EndToleranceRatio);
        return reason == PlaybackEndReason.EndOfStream && LastPosition >= Duration - tolerance
            ? PlaybackEnd.Finished
            : PlaybackEnd.Interrupted;
    }

    /// <summary>Whether there is anything worth telling the server.</summary>
    public bool CanSave => HasStarted && Duration > 0;
}
