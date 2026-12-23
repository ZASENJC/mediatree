using System;
using System.Collections.Generic;
using System.Linq;
using MediaTree.Windows.Providers;

namespace MediaTree.Windows.Services;

/// <summary>Turns whatever the user typed or pasted into server addresses worth trying, best guess first.</summary>
public static class ServerAddress
{
    public const int MediaTreePort = 27580;
    public const int JellyfinPort = 8096;

    public static IReadOnlyList<Uri> Candidates(MediaSourceKind kind, string? input)
    {
        var text = Clean(input);
        if (text.Length == 0)
        {
            throw new FormatException("请填写服务器地址，例如 192.168.1.10:27580。");
        }

        var hasScheme = text.Contains("://", StringComparison.Ordinal);
        if (hasScheme
            && !text.StartsWith("http://", StringComparison.OrdinalIgnoreCase)
            && !text.StartsWith("https://", StringComparison.OrdinalIgnoreCase))
        {
            throw new FormatException("服务器地址要以 http:// 或 https:// 开头。");
        }

        var scheme = text.StartsWith("https://", StringComparison.OrdinalIgnoreCase) ? "https" : "http";
        var rest = hasScheme ? text[(text.IndexOf("://", StringComparison.Ordinal) + 3)..] : text;
        var authorityEnd = rest.IndexOfAny(['/', '?', '#']);
        var authority = authorityEnd < 0 ? rest : rest[..authorityEnd];
        // Never keep an account that was pasted as part of the address: addresses are stored in a plain file.
        authority = authority[(authority.LastIndexOf('@') + 1)..];
        if (authority.Count(c => c == ':') > 1 && !authority.StartsWith('['))
        {
            authority = $"[{authority}]";
        }

        var path = kind == MediaSourceKind.RemoteMediaTree || authorityEnd < 0 ? "/" : JellyfinBasePath(rest[authorityEnd..]);
        var portStart = authority.LastIndexOf(':');
        var hasPort = portStart > authority.LastIndexOf(']') && portStart < authority.Length - 1;
        if (portStart > authority.LastIndexOf(']') && !hasPort)
        {
            authority = authority[..portStart];
        }

        if (!Uri.TryCreate($"{scheme}://{authority}{path}", UriKind.Absolute, out var parsed)
            || string.IsNullOrWhiteSpace(parsed.Host)
            || authority.Any(char.IsWhiteSpace))
        {
            throw new FormatException("看不懂这个服务器地址。请填写类似 192.168.1.10:27580 或 https://media.example.com 的地址。");
        }

        if (hasPort || scheme == "https")
        {
            return [parsed];
        }

        // Without a port, the default MediaTree port comes first and a reverse proxy on port 80 second.
        var defaultPort = kind == MediaSourceKind.RemoteMediaTree ? MediaTreePort : JellyfinPort;
        return [new UriBuilder(parsed) { Port = defaultPort }.Uri, parsed];
    }

    private static string Clean(string? input)
        => (input ?? "")
            .Trim()
            .Replace('：', ':')
            .Replace('／', '/')
            .Replace('。', '.')
            .Trim('"', '\'', '“', '”', '<', '>')
            .Trim();

    /// <summary>Jellyfin and Emby may live under a base path; drop only the part that belongs to their web page.</summary>
    private static string JellyfinBasePath(string pathAndQuery)
    {
        var end = pathAndQuery.IndexOfAny(['?', '#']);
        var path = end < 0 ? pathAndQuery : pathAndQuery[..end];
        var web = path.IndexOf("/web", StringComparison.OrdinalIgnoreCase);
        if (web >= 0 && (web + 4 == path.Length || path[web + 4] == '/'))
        {
            path = path[..web];
        }

        path = path.Trim('/');
        return path.Length == 0 ? "/" : $"/{path}/";
    }
}
