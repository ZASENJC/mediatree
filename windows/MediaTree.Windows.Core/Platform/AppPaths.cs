using System;
using System.IO;

namespace MediaTree.Windows.Platform;

public static class AppPaths
{
    public static string MpvDirectory => Path.Combine(AppContext.BaseDirectory, "mpv");

    public static string RoamingDirectory => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        "MediaTree");

    public static string LogsDirectory => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "MediaTree",
        "logs");

    /// <summary>Settings of this program. Older versions kept their server's library next to it, in "data".</summary>
    public static string WindowsStateDirectory => Path.Combine(RoamingDirectory, "windows");

    public static void EnsureLogsDirectory()
    {
        Directory.CreateDirectory(LogsDirectory);
    }
}
