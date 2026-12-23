using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.Json;

namespace MediaTree.Windows.Services;

/// <param name="Path">Where the data really is on disk, so Explorer can open it.</param>
/// <param name="MediaFolders">Folders the user had added; the server needs them mounted to find the videos again.</param>
public sealed record LegacyDataFolder(string Path, DateTime LastUsedUtc, IReadOnlyList<string> MediaFolders);

/// <summary>
/// Finds what versions with a bundled server left behind. Strictly read-only: this program never moves,
/// edits or deletes that data, including the old saved account.
/// </summary>
public static class LegacyLocalData
{
    private const string PackagePrefix = "ZASENJC.MediaTree_";

    public static IReadOnlyList<LegacyDataFolder> Find()
        => Find(
            Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData));

    public static IReadOnlyList<LegacyDataFolder> Find(string roamingRoot, string localRoot)
    {
        // Windows redirects the AppData writes of an installed (MSIX) app into its package folder. The app itself sees
        // that copy at both places, so list the package folder first and skip the plain path when it is the same data.
        var folders = new List<LegacyDataFolder>();
        var seen = new HashSet<(long, DateTime)>();
        foreach (var directory in PackageDataDirectories(localRoot).Append(Path.Combine(roamingRoot, "MediaTree", "data")))
        {
            try
            {
                var database = new FileInfo(Path.Combine(directory, "browser.db"));
                var config = new FileInfo(Path.Combine(directory, "config.json"));
                var marker = database.Exists ? database : config;
                if (marker.Exists && seen.Add((marker.Length, marker.LastWriteTimeUtc)))
                {
                    folders.Add(new LegacyDataFolder(directory, marker.LastWriteTimeUtc, ReadMediaFolders(config)));
                }
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                ShellLogger.Error(ex, "Could not inspect an old data folder.");
            }
        }

        return folders.OrderByDescending(folder => folder.LastUsedUtc).ToList();
    }

    /// <summary>
    /// The account the old version kept for its own server. It is often one the program made up itself,
    /// so after moving the data to a server this is the only way for the user to sign in.
    /// </summary>
    public static MediaSourceCredentials? LoadAccount(string? filePath = null)
    {
        var path = filePath ?? Path.Combine(AppPaths.WindowsStateDirectory, "session.dpapi.json");
        if (!File.Exists(path))
        {
            return null;
        }

        try
        {
            using var envelope = JsonDocument.Parse(File.ReadAllText(path));
            var payload = envelope.RootElement.GetProperty("Payload").GetString() ?? "";
            var account = Encoding.UTF8.GetString(MediaSourceCredentialStore.Protector.Unprotect(Convert.FromBase64String(payload)));
            using var document = JsonDocument.Parse(account);
            var username = document.RootElement.GetProperty("Username").GetString();
            var password = document.RootElement.GetProperty("Password").GetString();
            return string.IsNullOrEmpty(username) || string.IsNullOrEmpty(password)
                ? null
                : new MediaSourceCredentials(username, password);
        }
        catch (Exception ex)
        {
            // Another Windows user or a reinstalled system: the old account is simply not available.
            ShellLogger.Error($"The old saved account could not be read ({ex.GetType().Name}).");
            return null;
        }
    }

    private static IEnumerable<string> PackageDataDirectories(string localRoot)
    {
        var packages = Path.Combine(localRoot, "Packages");
        try
        {
            return Directory.Exists(packages)
                ? Directory.GetDirectories(packages, PackagePrefix + "*")
                    .Select(package => Path.Combine(package, "LocalCache", "Roaming", "MediaTree", "data"))
                : [];
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return [];
        }
    }

    private static IReadOnlyList<string> ReadMediaFolders(FileInfo config)
    {
        if (!config.Exists)
        {
            return [];
        }

        try
        {
            using var document = JsonDocument.Parse(File.ReadAllText(config.FullName));
            return document.RootElement.TryGetProperty("extra_media_roots", out var roots) && roots.ValueKind == JsonValueKind.Array
                ? roots.EnumerateArray()
                    .Where(root => root.ValueKind == JsonValueKind.String)
                    .Select(root => root.GetString() ?? "")
                    .Where(root => root.Length > 0)
                    .ToList()
                : [];
        }
        catch (Exception ex) when (ex is JsonException or InvalidOperationException)
        {
            return [];
        }
    }
}
