using System;
using MediaTree.Windows.Models;

namespace MediaTree.Windows.Services;

public enum ScanPhase
{
    Running,
    Finished,
    /// <summary>The server has not answered for so long that asking on makes no sense.</summary>
    LostContact,
}

/// <summary>Turns repeated status polls into "still running", "finished" or "lost contact".</summary>
public sealed class ScanProgress
{
    /// <summary>A scan that was just accepted may not show up in the status yet.</summary>
    private static readonly TimeSpan StartGrace = TimeSpan.FromSeconds(6);
    private static readonly TimeSpan GiveUpAfter = TimeSpan.FromMinutes(2);

    private readonly DateTimeOffset _startedAt;
    private DateTimeOffset _lastAnswerAt;
    private bool _sawRunning;

    public ScanProgress(DateTimeOffset now)
    {
        _startedAt = now;
        _lastAnswerAt = now;
    }

    public string Text { get; private set; } = "扫描已开始…";

    public ScanPhase Observe(ScanStatusDto status, DateTimeOffset now)
    {
        _lastAnswerAt = now;
        if (IsRunning(status.Status))
        {
            _sawRunning = true;
            var action = status.Status == "scraping" ? "正在获取影片资料" : "正在扫描文件";
            Text = status.Total > 0 ? $"{action}：{status.Done}/{status.Total}" : $"{action}…";
            return ScanPhase.Running;
        }

        if (!_sawRunning && status.Status is "not_found" or "idle" && now - _startedAt < StartGrace)
        {
            return ScanPhase.Running;
        }

        Text = !string.IsNullOrWhiteSpace(status.Error)
            ? $"扫描没有完成：{status.Error}"
            : !string.IsNullOrWhiteSpace(status.CleanupSkipped)
                ? "扫描完成。有些影片文件在服务器上找不到，记录已保留；请检查服务器的媒体目录有没有挂好。"
                : "扫描完成。";
        return ScanPhase.Finished;
    }

    public ScanPhase ObserveFailure(Exception error, DateTimeOffset now)
    {
        if (now - _lastAnswerAt < GiveUpAfter)
        {
            Text = "暂时查不到扫描进度，正在重试…";
            return ScanPhase.Running;
        }

        Text = $"查不到扫描进度：{error.Message} 扫描可能仍在服务器上进行，稍后刷新即可。";
        return ScanPhase.LostContact;
    }

    public static bool IsRunning(string? status)
        => status is "scanning" or "scanned" or "scraping" or "queued" or "pending" or "running";
}
