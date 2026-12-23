using System;

namespace MediaTree.Windows.Providers;

/// <summary>One server the app can browse: where it is, and the services that talk to it.</summary>
public sealed class MediaProvider
{
    public MediaProvider(MediaSourceProfile profile, MediaTreeServices services)
    {
        Profile = profile ?? throw new ArgumentNullException(nameof(profile));
        Services = services ?? throw new ArgumentNullException(nameof(services));
    }

    public MediaSourceProfile Profile { get; }
    public MediaTreeServices Services { get; }
}
