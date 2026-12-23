using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using Xunit;

namespace MediaTree.Windows.Tests;

public sealed class ServerAddressTests
{
    [Theory]
    [InlineData("192.168.1.10", "http://192.168.1.10:27580/ http://192.168.1.10/")]
    [InlineData("  nas.local  ", "http://nas.local:27580/ http://nas.local/")]
    [InlineData("nas:8080", "http://nas:8080/")]
    [InlineData("http://nas:80", "http://nas/")]
    [InlineData("http://nas", "http://nas:27580/ http://nas/")]
    [InlineData("HTTPS://Media.Example.com", "https://media.example.com/")]
    [InlineData("https://media.example.com:8443/", "https://media.example.com:8443/")]
    [InlineData("http://nas:27580/settings?tab=1#top", "http://nas:27580/")]
    [InlineData("http://nas:27580///", "http://nas:27580/")]
    [InlineData("nas:27580/api/health", "http://nas:27580/")]
    [InlineData("http://nas:/", "http://nas:27580/ http://nas/")]
    [InlineData("192。168。1。10：27580", "http://192.168.1.10:27580/")]
    [InlineData("[fd00::1]:27580", "http://[fd00::1]:27580/")]
    [InlineData("fd00::1", "http://[fd00::1]:27580/ http://[fd00::1]/")]
    [InlineData("http://admin:secret@nas:27580", "http://nas:27580/")]
    [InlineData("\"nas:27580\"", "http://nas:27580/")]
    public void MediaTreeAddressesAreCompleted(string input, string expected)
        => Assert.Equal(expected.Split(' '), ServerAddress.Candidates(MediaSourceKind.RemoteMediaTree, input).Select(uri => uri.ToString()));

    [Theory]
    [InlineData("nas", "http://nas:8096/ http://nas/")]
    [InlineData("http://nas:8096/web/index.html#!/home", "http://nas:8096/")]
    [InlineData("https://home.example.com/jellyfin/web/#/home", "https://home.example.com/jellyfin/")]
    [InlineData("https://home.example.com/webmedia", "https://home.example.com/webmedia/")]
    public void JellyfinAddressesKeepTheirBasePath(string input, string expected)
        => Assert.Equal(expected.Split(' '), ServerAddress.Candidates(MediaSourceKind.Jellyfin, input).Select(uri => uri.ToString()));

    [Theory]
    [InlineData("")]
    [InlineData("   ")]
    [InlineData(null)]
    [InlineData("ftp://nas")]
    [InlineData("http://")]
    [InlineData("nas:notaport")]
    [InlineData("nas:99999")]
    [InlineData("my server")]
    public void UnusableAddressesAreExplained(string? input)
    {
        var error = Assert.Throws<FormatException>(() => ServerAddress.Candidates(MediaSourceKind.RemoteMediaTree, input));
        Assert.Contains("地址", error.Message);
    }

    [Theory]
    [InlineData("1.0.08", "1.0.15", true)]
    [InlineData("v1.0.14", "1.0.15", true)]
    [InlineData("1.0.15", "1.0.15", false)]
    [InlineData("1.1.0", "1.0.15", false)]
    [InlineData("1.1.02+abc", "1.1.2", false)]
    [InlineData("dev", "1.0.15", false)]
    [InlineData("开发版", "1.0.15", false)]
    public void VersionsCompareByNumber(string version, string than, bool older)
        => Assert.Equal(older, AppVersion.IsOlder(version, than));
}
