using System;
using MediaTree.Windows.Providers;

namespace MediaTree.Windows.Services;

/// <summary>What pages need from the running app: the window, and the server in use.</summary>
public static class AppServices
{
    public static MainWindow? MainWindow { get; set; }

    public static ServerSession Session { get; } = new();

    public static MediaProvider ActiveProvider
        => Session.Active ?? throw new InvalidOperationException("还没有连接服务器。");

    public static MediaTreeServices Media => ActiveProvider.Services;

    public static bool IsReady => Session.Active is not null;

    /// <summary>Jellyfin and Emby can be watched here but not managed.</summary>
    public static bool SupportsMediaTreeLibraryManagement
        => Session.Active?.Profile.Kind == MediaSourceKind.RemoteMediaTree;
}
