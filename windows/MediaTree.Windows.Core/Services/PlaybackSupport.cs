using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace MediaTree.Windows.Services;

/// <summary>What the player page needs from the server besides the video itself.</summary>
public static class PlaybackSupport
{
    /// <param name="selected">Position of the external subtitle to show, or -1 for none of them.</param>
    public static async Task<IReadOnlyList<ExternalSubtitle>> GetExternalSubtitlesAsync(
        IMediaApiClient api,
        int movieId,
        int selected = 0,
        CancellationToken cancellationToken = default)
    {
        var tracks = await api.GetSubtitleTracksAsync(movieId, cancellationToken);
        var subtitles = new List<ExternalSubtitle>();
        foreach (var track in tracks.Where(track => track.IsExternal))
        {
            var uri = await api.BuildSubtitleUrlAsync(movieId, track.Index, cancellationToken);
            var title = FirstNonEmpty(track.Title, track.Name, track.Language, $"外挂字幕 {subtitles.Count + 1}");
            subtitles.Add(new ExternalSubtitle(uri, title, track.Language ?? "", subtitles.Count == selected));
        }

        return subtitles;
    }

    /// <summary>
    /// The player only knows that it got no data. Asking the server for the same video tells a server that is
    /// down apart from an expired session, a removed video, or a file that cannot be played.
    /// </summary>
    public static async Task<PlaybackProblem> DescribeProblemAsync(
        IMediaApiClient api,
        int movieId,
        PlaybackEnd end,
        CancellationToken cancellationToken = default)
    {
        var what = end == PlaybackEnd.Interrupted ? "播放中断了。" : "视频没能打开。";
        try
        {
            await api.GetMovieDetailAsync(movieId, cancellationToken);
        }
        catch (MediaServerException ex)
        {
            return ex.Kind switch
            {
                ServerErrorKind.Unauthorized => new($"{what}登录已经失效，重新登录后可以继续播放。", NeedsSignIn: true),
                ServerErrorKind.NotFound => new($"{what}这部影片已经不在服务器的媒体库里了。", NeedsSignIn: false),
                _ => new($"{what}{ex.Message}", NeedsSignIn: false),
            };
        }

        return end == PlaybackEnd.Interrupted
            ? new($"{what}服务器现在可以连上，点“重试”会从刚才的位置继续。", NeedsSignIn: false)
            : new($"{what}服务器可以连上，可能是视频文件被移走了，或者服务器暂时读不到它。", NeedsSignIn: false);
    }

    private static string FirstNonEmpty(params string?[] values)
        => values.First(value => !string.IsNullOrWhiteSpace(value))!;
}

public sealed record PlaybackProblem(string Message, bool NeedsSignIn);
