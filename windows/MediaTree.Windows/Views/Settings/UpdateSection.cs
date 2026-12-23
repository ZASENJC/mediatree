using System;
using System.Diagnostics;
using System.Linq;
using System.Reflection;
using System.Threading.Tasks;
using MediaTree.Windows.Models;
using MediaTree.Windows.Platform;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>The version of the server. Updating it is something the server does itself.</summary>
internal sealed class ServerUpdateSection : SettingsSection
{
    private const int ShownVersions = 3;
    private readonly TextBlock _versionText = FluentTheme.Body("正在读取…", 14);
    private readonly TextBlock _progressText = FluentTheme.Body("", 13);
    private readonly StackPanel _versions = new() { Spacing = 10 };
    private readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromSeconds(2) };
    private UpdateCheckResultDto? _available;
    private UpdateStatusDto? _status;
    private bool _isPolling;

    public ServerUpdateSection()
        : base("更新：服务器", "SettingsServerUpdateCard")
    {
        AutomationProperties.SetAutomationId(_versionText, "SettingsServerVersion");
        AutomationProperties.SetAutomationId(_progressText, "SettingsServerUpdateProgress");
        Body.Children.Add(FluentTheme.Body("这里更新的是服务器，和这个 Windows 程序的版本是两回事。", 13));
        Body.Children.Add(_versionText);
        Body.Children.Add(_progressText);
        _progressText.Visibility = Visibility.Collapsed;
        Body.Children.Add(_versions);
        var actions = Row();
        AddButton(actions, "检查服务器更新", "SettingsCheckServerUpdate", CheckAsync);
        Body.Children.Add(actions);
        AddStatusLine();
        _timer.Tick += async (_, _) => await PollAsync();
    }

    private static bool CanUpdate => AppServices.SupportsMediaTreeLibraryManagement;

    public override async Task LoadAsync()
    {
        try
        {
            await ShowVersionAsync();
            _status = await AppServices.Media.Updates.GetStatusAsync();
            ShowProgress();
            await CheckAsync();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to load the server version.");
            ShowStatus($"没有读到服务器版本：{ex.Message}", isError: true);
        }
    }

    public override void Stop() => _timer.Stop();

    private async Task ShowVersionAsync()
    {
        var version = await AppServices.Media.Updates.GetVersionAsync();
        _versionText.Text = $"服务器当前版本：{version.Version}";
    }

    private async Task CheckAsync()
    {
        ShowStatus("正在检查更新…");
        _available = await AppServices.Media.Updates.CheckForUpdatesAsync();
        ShowVersions();
        ShowStatus(!string.IsNullOrWhiteSpace(_available.Error)
            ? $"服务器没有查到更新信息：{_available.Error}"
            : _available.HasUpdate
                ? "服务器有新版本。"
                : "服务器已经是最新版本。");
    }

    private void ShowVersions()
    {
        _versions.Children.Clear();
        foreach (var version in (_available?.Versions ?? []).Take(ShownVersions))
        {
            _versions.Children.Add(CreateVersionTile(version));
        }
    }

    private Border CreateVersionTile(VersionEntryDto version)
    {
        var name = string.IsNullOrWhiteSpace(version.DisplayVersion) ? version.Version : version.DisplayVersion;
        var current = _available?.EffectiveVersion is { Length: > 0 } effective ? effective : _available?.CurrentVersion ?? "";
        var isOlder = AppVersion.IsOlder(version.Version, current);
        var isCurrent = !isOlder && !AppVersion.IsOlder(current, version.Version);
        var id = IdPart(version.Version);

        var stack = new StackPanel { Spacing = 8 };
        stack.Children.Add(Heading(isCurrent ? $"{name}（当前版本）" : name));
        if (!isCurrent && version.NeedsNewImage)
        {
            stack.Children.Add(FluentTheme.Body(
                "这个版本需要更换服务器的 Docker 镜像。请在服务器上运行 docker compose pull，再运行 docker compose up -d。", 13));
        }

        var actions = Row();
        AddButton(actions, "更新日志", $"SettingsServerChangelog_{id}", () => ShowChangelogAsync(version.Version, name));
        if (!isCurrent && CanRollBackTo(version))
        {
            AddButton(actions, "回到这个版本", $"SettingsServerRollback_{id}", () => ChangeVersionAsync(
                $"把服务器退回 {name}", () => AppServices.Media.Updates.RollbackAsync()));
        }
        else if (!isCurrent && !isOlder && !version.NeedsNewImage)
        {
            AddButton(actions, "更新服务器", $"SettingsServerUpdate_{id}", () => ChangeVersionAsync(
                $"把服务器更新到 {name}", () => AppServices.Media.Updates.PerformUpdateAsync(version.Version)), FluentButtonStyle.Accent);
        }

        stack.Children.Add(actions);
        return Tile(stack, $"SettingsServerVersion_{id}");
    }

    private bool CanRollBackTo(VersionEntryDto version)
        => _status is { CanRollback: true, RollbackVersion.Length: > 0 }
            && AppVersion.TryParse(_status.RollbackVersion, out var rollback)
            && AppVersion.TryParse(version.Version, out var candidate)
            && rollback == candidate;

    private async Task ChangeVersionAsync(string title, Func<Task<UpdateActionResultDto>> action)
    {
        if (!await ConfirmAsync(title, "服务器会重新启动，正在使用它的其他设备会断开一会儿。", "开始"))
        {
            return;
        }

        ShowStatus("");
        _progressText.Text = "已经通知服务器…";
        _progressText.Visibility = Visibility.Visible;
        _timer.Start();
        try
        {
            var result = await action();
            if (!string.IsNullOrWhiteSpace(result.Error))
            {
                throw new InvalidOperationException(result.Error);
            }
        }
        catch (MediaServerException ex) when (ex.IsConnectionProblem)
        {
            // The server may already be restarting; the timer finds out how it ended.
            ShellLogger.Error(ex, "The server went away while updating.");
        }
        catch
        {
            _timer.Stop();
            _progressText.Visibility = Visibility.Collapsed;
            throw;
        }
    }

    private async Task PollAsync()
    {
        if (_isPolling)
        {
            return;
        }

        _isPolling = true;
        try
        {
            _status = await AppServices.Media.Updates.GetStatusAsync();
            ShowProgress();
            if (IsBusy(_status))
            {
                return;
            }

            _timer.Stop();
            await ShowVersionAsync();
            await CheckAsync();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Could not read the update status.");
            _progressText.Text = "服务器正在重新启动，等它回来…";
        }
        finally
        {
            _isPolling = false;
        }
    }

    private void ShowProgress()
    {
        if (_status is null || !CanUpdate)
        {
            return;
        }

        var percent = _status.Total > 0 ? $"（{Math.Min(100, _status.Downloaded * 100 / _status.Total)}%）" : "";
        var label = _status.Status switch
        {
            "downloading" => $"正在下载{percent}",
            "verifying" => "正在检查安装包",
            "installing" => "正在安装",
            "restarting" => "正在重新启动",
            "success" => "上次更新已完成",
            "error" => $"上次更新失败：{_status.Message}",
            _ => "",
        };
        _progressText.Text = label;
        _progressText.Foreground = _status.Status == "error" ? FluentTheme.Error : FluentTheme.TextSecondary;
        _progressText.Visibility = label.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (IsBusy(_status))
        {
            _timer.Start();
        }
    }

    private static bool IsBusy(UpdateStatusDto status)
        => status.Status is "downloading" or "verifying" or "installing" or "restarting";

    private static async Task ShowChangelogAsync(string version, string name)
    {
        var changelog = await AppServices.Media.Updates.GetChangelogAsync(version);
        var text = FluentTheme.Body(string.IsNullOrWhiteSpace(changelog.Body) ? "这个版本没有写更新日志。" : changelog.Body, 14);
        text.IsTextSelectionEnabled = true;
        await new WindowModalDialog($"{name} 更新日志", text, "知道了", "关闭").ShowAsync();
    }
}

/// <summary>The version of this program. It is downloaded and installed by hand.</summary>
internal sealed class ClientUpdateSection : SettingsSection
{
    private readonly string _currentVersion = ClientUpdateService.CurrentVersion(Assembly.GetExecutingAssembly());
    private string _downloadPage = ClientUpdateService.ReleasesPage;

    public ClientUpdateSection()
        : base("更新：这个 Windows 程序", "SettingsClientUpdateCard")
    {
        var versionText = FluentTheme.Body($"程序当前版本：{_currentVersion}", 14);
        AutomationProperties.SetAutomationId(versionText, "SettingsClientVersion");
        Body.Children.Add(versionText);
        AddStatusLine();
        AddButton(Body, "检查程序更新", "SettingsCheckClientUpdate", CheckAsync);
        AddButton(Body, "打开下载页面", "SettingsOpenDownloadPage", () => OpenAsync(_downloadPage));
        AddButton(Body, "打开日志文件夹", "SettingsOpenLogs", () =>
        {
            AppPaths.EnsureLogsDirectory();
            return OpenAsync(AppPaths.LogsDirectory);
        });
    }

    private async Task CheckAsync()
    {
        ShowStatus("正在检查更新…");
        using var service = new ClientUpdateService();
        var update = await service.CheckAsync(_currentVersion);
        _downloadPage = update.PageUrl;
        ShowStatus(update.LatestVersion.Length == 0
            ? "还没有发布过 Windows 安装包。"
            : update.HasUpdate
                ? $"有新版本 {update.LatestVersion}。请点“打开下载页面”，下载后安装。"
                : $"已经是最新版本（最新发布：{update.LatestVersion}）。");
    }

    private static Task OpenAsync(string target)
    {
        Process.Start(new ProcessStartInfo { FileName = target, UseShellExecute = true });
        return Task.CompletedTask;
    }
}
