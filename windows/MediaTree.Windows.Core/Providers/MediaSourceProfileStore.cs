using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;

namespace MediaTree.Windows.Providers;

/// <param name="ActiveSourceId">Empty when no server has been saved yet.</param>
public sealed record MediaSourceProfileState(string ActiveSourceId, List<MediaSourceProfileRecord> Sources)
{
    public MediaSourceProfileRecord? Active
        => Sources.Find(source => string.Equals(source.Id, ActiveSourceId, StringComparison.OrdinalIgnoreCase));
}

public sealed record MediaSourceProfileRecord(string Id, MediaSourceKind Kind, string DisplayName, string Endpoint);

/// <summary>The saved servers. Accounts are kept apart, encrypted, in <see cref="Services.MediaSourceCredentialStore"/>.</summary>
public static class MediaSourceProfileStore
{
    private static readonly JsonSerializerOptions JsonOptions = new() { WriteIndented = true };

    public static string DefaultFilePath => Path.Combine(AppPaths.WindowsStateDirectory, "media-sources.json");

    public static MediaSourceProfileState Load(string? filePath = null)
    {
        var path = filePath ?? DefaultFilePath;
        if (!File.Exists(path))
        {
            return new MediaSourceProfileState("", []);
        }

        try
        {
            return Normalize(JsonSerializer.Deserialize<StoredState>(File.ReadAllText(path)));
        }
        catch (JsonException ex)
        {
            ShellLogger.Error(ex, "The saved server list is damaged; keeping a copy and starting with an empty list.");
            AtomicFile.KeepDamagedCopy(path);
            return new MediaSourceProfileState("", []);
        }
    }

    /// <summary>Adds a server, or updates it when <paramref name="sourceId"/> or the same address is already saved.</summary>
    public static MediaSourceProfileRecord Save(
        MediaSourceKind kind,
        string displayName,
        Uri endpoint,
        string? sourceId = null,
        string? filePath = null)
    {
        var profile = new MediaSourceProfile(kind, displayName, endpoint);
        var address = profile.Endpoint.ToString();
        var state = Load(filePath);
        var sameAddress = state.Sources.FindIndex(source => source.Kind == kind && SameText(source.Endpoint, address));
        var index = string.IsNullOrWhiteSpace(sourceId)
            ? sameAddress
            : state.Sources.FindIndex(source => SameText(source.Id, sourceId));
        if (index < 0 && !string.IsNullOrWhiteSpace(sourceId))
        {
            throw new ArgumentException("Media source does not exist.", nameof(sourceId));
        }

        if (sameAddress >= 0 && sameAddress != index)
        {
            throw new InvalidOperationException($"这个地址已经保存为“{state.Sources[sameAddress].DisplayName}”了。");
        }

        // An id never changes once assigned, because the encrypted account is filed under it.
        var record = new MediaSourceProfileRecord(index >= 0 ? state.Sources[index].Id : NewId(state, kind, address), kind, profile.DisplayName, address);
        if (index >= 0)
        {
            state.Sources[index] = record;
        }
        else
        {
            state.Sources.Add(record);
        }

        Write(state, filePath);
        return record;
    }

    public static MediaSourceProfileState SetActive(string sourceId, string? filePath = null)
    {
        var state = Load(filePath);
        var record = state.Sources.Find(source => SameText(source.Id, sourceId))
            ?? throw new ArgumentException("Media source must be saved before it can be activated.", nameof(sourceId));
        return Write(state with { ActiveSourceId = record.Id }, filePath);
    }

    /// <summary>Removes a server. When it was the active one, the next saved server takes over.</summary>
    public static MediaSourceProfileState Remove(string sourceId, string? filePath = null)
    {
        var state = Load(filePath);
        if (state.Sources.RemoveAll(source => SameText(source.Id, sourceId)) == 0)
        {
            throw new ArgumentException("Media source does not exist.", nameof(sourceId));
        }

        return Write(state, filePath);
    }

    private static MediaSourceProfileState Write(MediaSourceProfileState state, string? filePath)
    {
        state = WithValidActive(state);
        var stored = new StoredState(state.ActiveSourceId, state.Sources
            .Select(source => new StoredSource(source.Id, source.Kind.ToString(), source.DisplayName, source.Endpoint))
            .ToList());
        AtomicFile.WriteAllText(filePath ?? DefaultFilePath, JsonSerializer.Serialize(stored, JsonOptions));
        return state;
    }

    private static MediaSourceProfileState WithValidActive(MediaSourceProfileState state)
        => state with { ActiveSourceId = state.Active?.Id ?? state.Sources.FirstOrDefault()?.Id ?? "" };

    private static MediaSourceProfileState Normalize(StoredState? stored)
    {
        var sources = new List<MediaSourceProfileRecord>();
        foreach (var source in stored?.Sources ?? [])
        {
            // Versions with a bundled server also stored a "LocalMediaTree" entry; there is nothing left to open for it.
            if (source is null
                || string.IsNullOrWhiteSpace(source.Id)
                || !Enum.TryParse<MediaSourceKind>(source.Kind, ignoreCase: true, out var kind)
                || !Enum.IsDefined(kind)
                || !Uri.TryCreate(source.Endpoint, UriKind.Absolute, out var endpoint)
                || endpoint.Scheme is not ("http" or "https"))
            {
                continue;
            }

            sources.RemoveAll(existing => SameText(existing.Id, source.Id));
            var name = string.IsNullOrWhiteSpace(source.DisplayName) ? endpoint.Host : source.DisplayName.Trim();
            sources.Add(new MediaSourceProfileRecord(source.Id, kind, name, endpoint.ToString()));
        }

        // Whoever used the bundled server but had also saved a remote one goes straight to the remote one.
        return WithValidActive(new MediaSourceProfileState(stored?.ActiveSourceId ?? "", sources));
    }

    private static string NewId(MediaSourceProfileState state, MediaSourceKind kind, string address)
    {
        var id = $"{kind}:{address.ToLowerInvariant()}";
        return state.Sources.Exists(source => SameText(source.Id, id)) ? $"{kind}:{Guid.NewGuid():N}" : id;
    }

    private static bool SameText(string? left, string? right)
        => string.Equals(left, right, StringComparison.OrdinalIgnoreCase);

    private sealed record StoredState(string? ActiveSourceId, List<StoredSource>? Sources);

    private sealed record StoredSource(string? Id, string? Kind, string? DisplayName, string? Endpoint);
}
