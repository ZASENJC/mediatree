using System;

namespace MediaTree.Windows.Providers;

public sealed record MediaSourceProfile
{
    public MediaSourceProfile(MediaSourceKind kind, string displayName, Uri endpoint)
    {
        if (string.IsNullOrWhiteSpace(displayName))
        {
            throw new ArgumentException("Media source display name is required.", nameof(displayName));
        }

        Kind = kind;
        DisplayName = displayName.Trim();
        Endpoint = endpoint ?? throw new ArgumentNullException(nameof(endpoint));
    }

    public MediaSourceKind Kind { get; }
    public string DisplayName { get; }
    public Uri Endpoint { get; }
}
