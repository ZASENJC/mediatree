using System;
using System.Collections.Generic;

namespace MediaTree.Windows.Services;

public sealed class MediaPlaybackSource
{
    public MediaPlaybackSource(string uri, IReadOnlyDictionary<string, string>? headers = null)
    {
        if (string.IsNullOrWhiteSpace(uri))
        {
            throw new ArgumentException("Playback source URI is required.", nameof(uri));
        }

        Uri = uri;
        Headers = headers ?? new Dictionary<string, string>();
    }

    /// <summary>Carries a media token: never log it or show it.</summary>
    public string Uri { get; }

    public IReadOnlyDictionary<string, string> Headers { get; }
}

/// <summary>A subtitle file next to the video. <see cref="Uri"/> carries a media token as well.</summary>
public sealed record ExternalSubtitle(string Uri, string Title, string Language, bool Selected);
