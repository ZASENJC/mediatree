namespace MediaTree.Windows.Providers;

public enum MediaSourceKind
{
    RemoteMediaTree,
    Jellyfin,
    Emby,
}

public static class MediaSourceKindExtensions
{
    public static string DisplayName(this MediaSourceKind kind)
        => kind == MediaSourceKind.RemoteMediaTree ? "MediaTree" : kind.ToString();
}
