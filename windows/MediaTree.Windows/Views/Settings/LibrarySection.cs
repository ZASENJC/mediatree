using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading.Tasks;
using MediaTree.Windows.Models;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace MediaTree.Windows.Views;

/// <summary>The libraries of the server in use: how each folder is identified, its password, and scanning.</summary>
internal sealed class LibrarySection : SettingsSection
{
    private static readonly IReadOnlyList<(string Value, string Label, string Description)> Scrapers =
    [
        ("tmdb_movie", "TMDB 电影", "这个文件夹只有电影"),
        ("tmdb_tv", "TMDB 剧集/番剧", "这个文件夹是剧集、番剧或电视剧"),
        ("tmdb_collection", "TMDB 合集", "按电影系列整理的文件夹"),
        ("bangumi", "Bangumi", "番剧和动画，资料可能不全"),
        ("javdatabase", "Javdatabase", "按番号识别"),
        ("auto", "自动", "混放时使用，识别可能不够准"),
        ("none", "不获取资料", "只列出文件，已有的资料会清掉"),
    ];

    private sealed class LibraryRow
    {
        public required string MediaRoot { get; init; }
        public required LibrarySettingDto Setting { get; init; }
        public required ComboBox ScraperBox { get; init; }
        public required PasswordBox PasswordBox { get; init; }
        public required TextBlock Status { get; init; }
        public required TextBlock Log { get; init; }
        public ScanProgress? Scan { get; set; }
    }

    private readonly StackPanel _list = new() { Spacing = 10 };
    private readonly List<LibraryRow> _rows = [];
    private readonly DispatcherTimer _scanTimer = new() { Interval = TimeSpan.FromSeconds(2) };
    private bool _isPolling;

    public LibrarySection()
        : base("媒体库", "SettingsLibraryCard")
    {
        Body.Children.Add(FluentTheme.Body("媒体库是服务器上 /media 下面的文件夹。要增加或去掉文件夹，请修改服务器的 docker-compose.yml 后重新启动服务器。", 13));
        Body.Children.Add(_list);
        AddStatusLine();
        _scanTimer.Tick += OnScanTimerTick;
    }

    public override async Task LoadAsync()
    {
        ShowStatus("正在读取媒体库…");
        try
        {
            var library = AppServices.Media.Library;
            var roots = (await library.GetMediaRootsAsync()).Items;
            var settings = await library.GetLibrarySettingsAsync();
            _list.Children.Clear();
            _rows.Clear();
            foreach (var root in roots)
            {
                var setting = settings.FirstOrDefault(item => LibraryService.RootsMatch(item.MediaRoot, root.Path));
                _list.Children.Add(CreateTile(root, setting ?? new LibrarySettingDto { MediaRoot = root.Path, Scraper = root.Scraper }));
            }

            ShowStatus(_rows.Count == 0 ? "服务器上没有媒体文件夹。" : "");
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to load the library settings.");
            ShowStatus($"没有读到媒体库：{ex.Message}", isError: true);
            return;
        }

        await ShowRunningScansAsync();
    }

    public override void Stop() => _scanTimer.Stop();

    private Border CreateTile(MediaRootDto root, LibrarySettingDto setting)
    {
        var id = IdPart(root.Path);
        var stack = new StackPanel { Spacing = 8 };
        stack.Children.Add(Heading(string.IsNullOrWhiteSpace(root.Label) ? root.Path : root.Label));
        stack.Children.Add(FluentTheme.Body($"{root.Path} · {root.MovieCount} 部{(root.Locked ? " · 有密码" : "")}", 12));

        var scraperBox = FluentTheme.ApplyComboBox(new ComboBox { Header = "识别方式", HorizontalAlignment = HorizontalAlignment.Stretch });
        AutomationProperties.SetAutomationId(scraperBox, $"SettingsLibraryScraper_{id}");
        foreach (var scraper in Scrapers)
        {
            scraperBox.Items.Add(new ComboBoxItem { Content = scraper.Label });
        }

        // A plugin installed on the server can be in use here; it must survive saving other changes.
        var current = Scrapers.ToList().FindIndex(scraper => scraper.Value == setting.Scraper);
        if (current < 0)
        {
            scraperBox.Items.Add(new ComboBoxItem { Content = setting.Scraper });
            current = Scrapers.Count;
        }

        var description = FluentTheme.Body("", 12);
        scraperBox.SelectionChanged += (_, _) =>
            description.Text = scraperBox.SelectedIndex >= 0 && scraperBox.SelectedIndex < Scrapers.Count
                ? Scrapers[scraperBox.SelectedIndex].Description
                : "服务器上安装的刮削插件";
        scraperBox.SelectedIndex = current;

        var passwordBox = PasswordInput(
            root.Locked ? "更换媒体库密码" : "给媒体库设密码",
            $"SettingsLibraryPassword_{id}",
            "不修改就留空");
        var status = FluentTheme.Body("", 13);
        status.Visibility = Visibility.Collapsed;
        AutomationProperties.SetAutomationId(status, $"SettingsLibraryRowStatus_{id}");
        var log = new TextBlock
        {
            FontFamily = new FontFamily("Consolas"),
            FontSize = 11,
            Foreground = FluentTheme.TextTertiary,
            TextWrapping = TextWrapping.Wrap,
            Visibility = Visibility.Collapsed,
        };
        AutomationProperties.SetAutomationId(log, $"SettingsLibraryScanLog_{id}");

        var row = new LibraryRow
        {
            MediaRoot = root.Path,
            Setting = setting,
            ScraperBox = scraperBox,
            PasswordBox = passwordBox,
            Status = status,
            Log = log,
        };
        _rows.Add(row);

        var actions = Row();
        AddButton(actions, "保存", $"SettingsSaveLibrary_{id}", () => SaveAsync(row), FluentButtonStyle.Accent);
        AddButton(actions, "重新识别", $"SettingsScanLibrary_{id}", () => RescanAsync(row));
        if (root.Locked)
        {
            AddButton(actions, "去掉密码", $"SettingsUnlockLibrary_{id}", () => RemovePasswordAsync(row));
        }

        foreach (var child in new UIElement[] { scraperBox, description, passwordBox, actions, status, log })
        {
            stack.Children.Add(child);
        }

        return Tile(stack, $"SettingsLibrary_{id}");
    }

    /// <summary>False when the user backed out.</summary>
    private static async Task<bool> SaveAsync(LibraryRow row)
    {
        var library = AppServices.Media.Library;
        var index = row.ScraperBox.SelectedIndex;
        var scraper = index >= 0 && index < Scrapers.Count ? Scrapers[index].Value : row.Setting.Scraper;
        if (scraper != row.Setting.Scraper)
        {
            if (scraper == "none"
                && !await ConfirmAsync("不再获取资料", $"保存后，服务器会立刻清掉“{row.MediaRoot}”里影片现有的标题、简介和封面。影片文件、观看进度和收藏不受影响。", "保存"))
            {
                return false;
            }

            await library.SaveLibrarySettingAsync(new LibrarySettingDto
            {
                MediaRoot = row.MediaRoot,
                Scraper = scraper,
                TmdbKey = row.Setting.TmdbKey,
                Enabled = row.Setting.Enabled,
            });
            row.Setting.Scraper = scraper;
        }

        if (row.PasswordBox.Password.Length > 0)
        {
            await library.SetLibraryPasswordAsync(row.MediaRoot, row.PasswordBox.Password);
            row.PasswordBox.Password = "";
        }

        ShowRowStatus(row, "已保存。");
        return true;
    }

    private async Task RemovePasswordAsync(LibraryRow row)
    {
        await AppServices.Media.Library.SetLibraryPasswordAsync(row.MediaRoot, "");
        await LoadAsync();
    }

    private async Task RescanAsync(LibraryRow row)
    {
        if (!await ConfirmAsync(
            "重新识别",
            $"会先清掉“{row.MediaRoot}”里影片现有的资料和封面，再重新扫描和获取。影片文件、观看进度和收藏不受影响。",
            "开始"))
        {
            return;
        }

        if (!await SaveAsync(row))
        {
            return;
        }

        ShowRowStatus(row, "正在开始…");
        await AppServices.Media.Library.ClearLibraryAsync(row.MediaRoot);
        await AppServices.Media.Library.StartScanAsync(row.MediaRoot);
        Track(row);
    }

    private void Track(LibraryRow row)
    {
        row.Scan = new ScanProgress(DateTimeOffset.UtcNow);
        ShowRowStatus(row, row.Scan.Text);
        _scanTimer.Start();
    }

    private async Task ShowRunningScansAsync()
    {
        foreach (var row in _rows.ToList())
        {
            try
            {
                if (ScanProgress.IsRunning((await AppServices.Media.Library.GetScanStatusAsync(row.MediaRoot)).Status))
                {
                    Track(row);
                }
            }
            catch (Exception ex)
            {
                ShellLogger.Error(ex, "Failed to check for a running scan.");
                return;
            }
        }
    }

    private async void OnScanTimerTick(object? sender, object args)
    {
        if (_isPolling)
        {
            return;
        }

        _isPolling = true;
        try
        {
            foreach (var row in _rows.Where(row => row.Scan is not null).ToList())
            {
                await PollAsync(row);
            }

            if (_rows.TrueForAll(row => row.Scan is null))
            {
                _scanTimer.Stop();
            }
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Polling the scan progress failed.");
        }
        finally
        {
            _isPolling = false;
        }
    }

    private static async Task PollAsync(LibraryRow row)
    {
        var library = AppServices.Media.Library;
        var scan = row.Scan!;
        ScanPhase phase;
        try
        {
            phase = scan.Observe(await library.GetScanStatusAsync(row.MediaRoot), DateTimeOffset.UtcNow);
            var log = await library.GetScanLogAsync(row.MediaRoot, 8);
            row.Log.Text = string.Join(Environment.NewLine, log.Lines);
            row.Log.Visibility = log.Lines.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        }
        catch (Exception ex)
        {
            phase = scan.ObserveFailure(ex, DateTimeOffset.UtcNow);
        }

        ShowRowStatus(row, scan.Text, isError: phase == ScanPhase.LostContact);
        if (phase != ScanPhase.Running)
        {
            row.Scan = null;
            library.NotifyLibrariesChanged();
        }
    }

    private static void ShowRowStatus(LibraryRow row, string message, bool isError = false)
    {
        row.Status.Text = message;
        row.Status.Foreground = isError ? FluentTheme.Error : FluentTheme.TextSecondary;
        row.Status.Visibility = Visibility.Visible;
    }
}
