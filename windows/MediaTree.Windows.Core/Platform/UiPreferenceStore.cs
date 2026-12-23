using System;
using System.Collections.Generic;
using System.IO;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace MediaTree.Windows.Platform;

public sealed class UiPreferenceState
{
    [JsonPropertyName("hideHomeTitleText")]
    public bool HideHomeTitleText { get; set; }

    [JsonPropertyName("showSourceName")]
    public bool ShowSourceName { get; set; }

    [JsonPropertyName("excludedFolders")]
    public List<string> ExcludedFolders { get; set; } = [];

    /// <summary>The user has read that this version no longer runs its own server.</summary>
    [JsonPropertyName("legacyDataNoticeSeen")]
    public bool LegacyDataNoticeSeen { get; set; }
}

public static class UiPreferenceStore
{
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        WriteIndented = true,
    };

    public static UiPreferenceState Load()
        => Load(PreferencesFilePath);

    public static UiPreferenceState Load(string filePath)
    {
        try
        {
            if (!File.Exists(filePath))
            {
                return new UiPreferenceState();
            }

            var json = File.ReadAllText(filePath);
            return JsonSerializer.Deserialize<UiPreferenceState>(json) ?? new UiPreferenceState();
        }
        catch
        {
            return new UiPreferenceState();
        }
    }

    public static void Save(UiPreferenceState state)
        => Save(state, PreferencesFilePath);

    /// <summary>Changes some preferences and keeps the rest as they are on disk.</summary>
    public static void Update(Action<UiPreferenceState> change, string? filePath = null)
    {
        var path = filePath ?? PreferencesFilePath;
        var state = Load(path);
        change(state);
        Save(state, path);
    }

    public static void Save(UiPreferenceState state, string filePath)
    {
        AtomicFile.WriteAllText(filePath, JsonSerializer.Serialize(state, JsonOptions));
    }

    private static string PreferencesFilePath => Path.Combine(AppPaths.WindowsStateDirectory, "ui-prefs.json");
}
