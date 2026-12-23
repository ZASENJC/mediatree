using System.Text;
using System.Text.Json;
using MediaTree.Windows.Models;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class SavedServerTests : IDisposable
{
    private readonly TemporaryDirectory _directory = new();
    private string ServersFile => _directory.File("media-sources.json");

    public void Dispose() => _directory.Dispose();

    private MediaSourceProfileRecord Save(string name, string address, string? id = null, MediaSourceKind kind = MediaSourceKind.RemoteMediaTree)
        => MediaSourceProfileStore.Save(kind, name, new Uri(address), id, ServersFile);

    [Fact]
    public void AFreshInstallHasNoServer()
    {
        var state = MediaSourceProfileStore.Load(ServersFile);
        Assert.Empty(state.Sources);
        Assert.Null(state.Active);
        Assert.False(File.Exists(ServersFile));
    }

    [Fact]
    public void ServersCanBeAddedEditedSwitchedAndRemoved()
    {
        var nas = Save("NAS", "http://nas:27580");
        var cloud = Save("云端", "https://media.example.com");
        Assert.Equal(nas, MediaSourceProfileStore.Load(ServersFile).Active);

        Assert.Equal(cloud, MediaSourceProfileStore.SetActive(cloud.Id, ServersFile).Active);
        var moved = Save("新 NAS", "http://nas2:27580", nas.Id);
        Assert.Equal(nas.Id, moved.Id);
        var state = MediaSourceProfileStore.Load(ServersFile);
        Assert.Equal(["新 NAS", "云端"], state.Sources.Select(source => source.DisplayName));
        Assert.Equal(cloud, state.Active);

        Assert.Equal(moved, MediaSourceProfileStore.Remove(cloud.Id, ServersFile).Active);
        Assert.Null(MediaSourceProfileStore.Remove(moved.Id, ServersFile).Active);
    }

    [Fact]
    public void AddingTheSameAddressAgainUpdatesIt()
    {
        var first = Save("NAS", "http://nas:27580");
        Assert.Equal(first.Id, Save("客厅", "http://NAS:27580/").Id);
        Assert.Equal("客厅", Assert.Single(MediaSourceProfileStore.Load(ServersFile).Sources).DisplayName);
    }

    [Fact]
    public void EditingOntoAnotherSavedAddressIsRefused()
    {
        Save("NAS", "http://nas:27580");
        var cloud = Save("云端", "https://media.example.com");
        Assert.Contains("NAS", Assert.Throws<InvalidOperationException>(() => Save("云端", "http://nas:27580", cloud.Id)).Message);
    }

    [Fact]
    public void AnAddressFreedByAnEditDoesNotInheritTheOldAccount()
    {
        var nas = Save("NAS", "http://nas:27580");
        Save("NAS", "http://nas2:27580", nas.Id);
        Assert.NotEqual(nas.Id, Save("另一台", "http://nas:27580").Id);
    }

    [Fact]
    public void AListFromTheBundledServerVersionStillLoads()
    {
        File.WriteAllText(ServersFile, """
            {
              "ActiveSourceId": "local-mediatree",
              "Sources": [
                { "Id": "local-mediatree", "Kind": "LocalMediaTree", "DisplayName": "本机 MediaTree", "Endpoint": "", "RequiresBundledBackend": true },
                { "Id": "RemoteMediaTree:http://nas:27580/", "Kind": "RemoteMediaTree", "DisplayName": "NAS", "Endpoint": "http://nas:27580/", "RequiresBundledBackend": false },
                { "Id": "Jellyfin:http://nas:8096/", "Kind": "Jellyfin", "DisplayName": "Jellyfin", "Endpoint": "http://nas:8096/", "RequiresBundledBackend": false }
              ]
            }
            """);
        var state = MediaSourceProfileStore.Load(ServersFile);
        Assert.Equal(["NAS", "Jellyfin"], state.Sources.Select(source => source.DisplayName));
        Assert.Equal("RemoteMediaTree:http://nas:27580/", state.Active!.Id);
    }

    [Fact]
    public void ADamagedListIsKeptAside()
    {
        File.WriteAllText(ServersFile, "{ broken");
        Assert.Empty(MediaSourceProfileStore.Load(ServersFile).Sources);
        Assert.Equal("{ broken", File.ReadAllText(ServersFile + ".damaged"));
    }

    [Fact]
    public void TheListNeverContainsAnAccount()
    {
        Save("NAS", ServerAddress.Candidates(MediaSourceKind.RemoteMediaTree, "http://admin:secret@nas:27580")[0].ToString());
        Assert.DoesNotContain("secret", File.ReadAllText(ServersFile));
    }

    [Fact]
    public void ServersAreGroupedByKind()
    {
        var jellyfin = Save("客厅", "http://nas:8096", kind: MediaSourceKind.Jellyfin);
        Save("NAS", "http://nas:27580");
        var groups = MediaSourceListPresenter.BuildGroups(MediaSourceProfileStore.SetActive(jellyfin.Id, ServersFile));
        Assert.Equal(["MediaTree", "Jellyfin"], groups.Select(group => group.Title));
        Assert.True(groups[1].Sources.Single().IsActive);
        Assert.False(groups[0].Sources.Single().IsActive);
    }

    [Fact]
    public void AccountsAreEncryptedAndCanBeRemoved()
    {
        var path = _directory.File("accounts.json");
        var account = new MediaSourceCredentials("admin-user", "sample-password");
        MediaSourceCredentialStore.Save("nas", account, path);

        var json = File.ReadAllText(path);
        Assert.DoesNotContain("admin-user", json);
        Assert.DoesNotContain("sample-password", json);
        Assert.DoesNotContain("sample-password", account.ToString());
        Assert.Equal(account, MediaSourceCredentialStore.Load("nas", path));
        MediaSourceCredentialStore.Clear("nas", path);
        Assert.Null(MediaSourceCredentialStore.Load("nas", path));
    }

    [Fact]
    public void PreferencesChangeOneAtATime()
    {
        var path = _directory.File("ui-prefs.json");
        UiPreferenceStore.Save(new UiPreferenceState { ExcludedFolders = ["剧集/花絮"] }, path);
        UiPreferenceStore.Update(state => state.LegacyDataNoticeSeen = true, path);
        var saved = UiPreferenceStore.Load(path);
        Assert.True(saved.LegacyDataNoticeSeen);
        Assert.Equal(["剧集/花絮"], saved.ExcludedFolders);
    }

    [Fact]
    public void OldServerDataIsFoundAndLeftAlone()
    {
        var roaming = _directory.File("Roaming");
        var local = _directory.File("Local");
        var data = Path.Combine(roaming, "MediaTree", "data");
        Assert.Empty(LegacyLocalData.Find(roaming, local));
        Directory.CreateDirectory(data);
        Assert.Empty(LegacyLocalData.Find(roaming, local));

        File.WriteAllText(Path.Combine(data, "browser.db"), "database");
        File.WriteAllText(Path.Combine(data, "config.json"), """{"extra_media_roots":["D:\\影视","E:\\Anime"],"auth_password_hash":"x"}""");
        var before = Snapshot(roaming);

        var folder = Assert.Single(LegacyLocalData.Find(roaming, local));
        Assert.Equal(data, folder.Path);
        Assert.Equal([@"D:\影视", @"E:\Anime"], folder.MediaFolders);
        Assert.Equal(before, Snapshot(roaming));
    }

    [Fact]
    public void AnInstalledPackageShowsItsRealFolderOnce()
    {
        var roaming = _directory.File("Roaming");
        var local = _directory.File("Local");
        var package = Path.Combine(local, "Packages", "ZASENJC.MediaTree_abc", "LocalCache", "Roaming", "MediaTree", "data");
        var merged = Path.Combine(roaming, "MediaTree", "data");
        foreach (var directory in new[] { package, merged })
        {
            Directory.CreateDirectory(directory);
            File.WriteAllText(Path.Combine(directory, "browser.db"), "database");
            File.SetLastWriteTimeUtc(Path.Combine(directory, "browser.db"), new DateTime(2026, 6, 1, 0, 0, 0, DateTimeKind.Utc));
        }

        Assert.Equal(package, Assert.Single(LegacyLocalData.Find(roaming, local)).Path);

        // A portable copy that was used separately is a second set of data.
        File.WriteAllText(Path.Combine(merged, "browser.db"), "another database");
        Assert.Equal([merged, package], LegacyLocalData.Find(roaming, local).Select(folder => folder.Path));
    }

    [Fact]
    public void TheOldSavedAccountCanBeReused()
    {
        var path = _directory.File("session.dpapi.json");
        Assert.Null(LegacyLocalData.LoadAccount(path));
        var secret = Encoding.UTF8.GetBytes("""{"Username":"mediatree-windows","Password":"generated"}""");
        File.WriteAllText(path, JsonSerializer.Serialize(new { Payload = Convert.ToBase64String(new XorProtector().Protect(secret)) }));
        Assert.Equal(new MediaSourceCredentials("mediatree-windows", "generated"), LegacyLocalData.LoadAccount(path));
        File.WriteAllText(path, """{"Payload":"AAAA"}""");
        Assert.Null(LegacyLocalData.LoadAccount(path));
    }

    private static string Snapshot(string root)
        => string.Join('\n', Directory.GetFiles(root, "*", SearchOption.AllDirectories).Order().Select(file => $"{file} {File.GetLastWriteTimeUtc(file):O} {File.ReadAllText(file)}"));
}
