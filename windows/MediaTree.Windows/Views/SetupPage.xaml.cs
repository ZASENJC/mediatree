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

namespace MediaTree.Windows.Views;

/// <summary>First use of a server: choose how to identify the videos in each folder the server offers.</summary>
public sealed partial class SetupPage : Page
{
    private sealed record ScraperOption(string Value, string Label, string Description);

    private static readonly IReadOnlyList<ScraperOption> ScraperOptions =
    [
        new("auto", "自动", "电影、剧集和动画混放时选这个，识别可能不够准"),
        new("tmdb_movie", "TMDB 电影", "这个文件夹只有电影"),
        new("tmdb_tv", "TMDB 剧集/番剧", "这个文件夹是剧集、番剧或电视剧"),
        new("tmdb_collection", "TMDB 合集", "按电影系列整理的文件夹"),
        new("bangumi", "Bangumi", "番剧和动画"),
        new("javdatabase", "Javdatabase", "按番号识别"),
        new("none", "不获取资料", "只列出文件"),
    ];

    private sealed record LibraryRow(string MediaRoot, ComboBox ScraperBox, PasswordBox PasswordBox);

    private readonly List<LibraryRow> _rows = [];
    private readonly StackPanel _librariesPanel = new() { Spacing = 12 };
    private readonly PasswordBox _tmdbTokenBox = new() { Header = "TMDB 读访问令牌（可以不填）", PlaceholderText = "以 eyJ 开头的 Read Access Token" };
    private readonly StackPanel _tmdbTokenSection = new() { Spacing = 6 };
    private readonly TextBlock _statusText = new() { TextWrapping = TextWrapping.Wrap, Foreground = FluentTheme.TextSecondary };
    private readonly Button _saveButton = new() { Content = "保存并开始扫描", IsEnabled = false };
    private readonly Button _refreshButton = new() { Content = "重新检查" };

    public SetupPage()
    {
        BuildContent();
        Loaded += async (_, _) => await LoadAsync();
    }

    private void BuildContent()
    {
        AutomationProperties.SetAutomationId(this, "SetupPage");
        var stack = new StackPanel { Spacing = 18, MaxWidth = 760, HorizontalAlignment = HorizontalAlignment.Left };
        stack.Children.Add(FluentTheme.Title("设置媒体库", 32));
        stack.Children.Add(FluentTheme.Body("下面是服务器上的媒体文件夹。选好每个文件夹怎样识别影片，服务器就会开始扫描并获取资料。", 15));
        stack.Children.Add(_librariesPanel);

        FluentTheme.ApplyPasswordInput(_tmdbTokenBox);
        AutomationProperties.SetAutomationId(_tmdbTokenBox, "SetupTmdbAccessToken");
        _tmdbTokenSection.Children.Add(_tmdbTokenBox);
        _tmdbTokenSection.Children.Add(FluentTheme.Body("用 TMDB 识别影片时需要，也可以之后在设置里补上。", 13));
        _tmdbTokenSection.Visibility = Visibility.Collapsed;
        stack.Children.Add(_tmdbTokenSection);

        AutomationProperties.SetAutomationId(_statusText, "SetupStatus");
        stack.Children.Add(_statusText);

        FluentTheme.ApplyButton(_saveButton, FluentButtonStyle.Accent);
        AutomationProperties.SetAutomationId(_saveButton, "SetupSave");
        _saveButton.Click += async (_, _) => await SaveAsync();
        FluentTheme.ApplyButton(_refreshButton);
        AutomationProperties.SetAutomationId(_refreshButton, "SetupRefresh");
        _refreshButton.Click += async (_, _) => await LoadAsync();
        var actions = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
        actions.Children.Add(_saveButton);
        actions.Children.Add(_refreshButton);
        stack.Children.Add(actions);

        var root = new Grid { Background = FluentTheme.Canvas, RequestedTheme = ElementTheme.Light, Padding = new Thickness(40) };
        root.SizeChanged += (_, args) => root.Padding = FluentTheme.SpaciousPagePadding(args.NewSize.Width);
        root.Children.Add(stack);
        Content = new ScrollViewer { Content = root };
    }

    private async Task LoadAsync()
    {
        _refreshButton.IsEnabled = false;
        ShowStatus("正在读取服务器上的媒体文件夹…");
        try
        {
            var setup = await AppServices.Media.Library.GetSetupStatusAsync();
            _rows.Clear();
            _librariesPanel.Children.Clear();
            foreach (var root in setup.Roots)
            {
                _librariesPanel.Children.Add(CreateLibraryCard(root));
            }

            _saveButton.IsEnabled = _rows.Count > 0;
            UpdateTmdbTokenSection();
            ShowStatus(_rows.Count > 0
                ? $"找到 {_rows.Count} 个文件夹。"
                : "服务器上没有媒体文件夹。请在服务器的 docker-compose.yml 里把影片文件夹挂载到 /media 下面（例如 /你的影片:/media/movies:ro），重新启动服务器，再点“重新检查”。");
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to load the server's media folders.");
            ShowStatus($"没有读到服务器的媒体文件夹：{ex.Message}", isError: true);
        }
        finally
        {
            _refreshButton.IsEnabled = true;
        }
    }

    private Border CreateLibraryCard(string mediaRoot)
    {
        var stack = new StackPanel { Spacing = 10 };
        stack.Children.Add(new TextBlock
        {
            Text = mediaRoot,
            FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
            Foreground = FluentTheme.TextPrimary,
            TextWrapping = TextWrapping.Wrap,
        });

        var scraperBox = FluentTheme.ApplyComboBox(new ComboBox { Header = "识别方式", MinWidth = 260 });
        AutomationProperties.SetAutomationId(scraperBox, $"SetupScraper_{mediaRoot}");
        foreach (var option in ScraperOptions)
        {
            scraperBox.Items.Add(new ComboBoxItem { Content = option.Label });
        }

        var description = FluentTheme.Body("", 13);
        scraperBox.SelectionChanged += (_, _) =>
        {
            description.Text = ScraperOptions[Math.Max(0, scraperBox.SelectedIndex)].Description;
            UpdateTmdbTokenSection();
        };
        var passwordBox = FluentTheme.ApplyPasswordInput(new PasswordBox
        {
            Header = "这个媒体库的密码（可以不填）",
            PlaceholderText = "留空就不设密码",
        });

        stack.Children.Add(scraperBox);
        stack.Children.Add(description);
        stack.Children.Add(passwordBox);
        _rows.Add(new LibraryRow(mediaRoot, scraperBox, passwordBox));
        scraperBox.SelectedIndex = 0;
        return FluentTheme.Card(stack, new Thickness(16));
    }

    private async Task SaveAsync()
    {
        _saveButton.IsEnabled = false;
        ShowStatus("正在保存…");
        try
        {
            var libraries = _rows.Select(row => new LibrarySetupDto
            {
                MediaRoot = row.MediaRoot,
                Scraper = ScraperOf(row),
                Password = row.PasswordBox.Password,
            }).ToList();
            await AppServices.Media.Library.SaveSetupAsync(libraries, _tmdbTokenBox.Password.Trim());
            ShellPage.Current?.ReloadActiveMediaSource();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to save the library setup.");
            ShowStatus($"没有保存成功：{ex.Message}", isError: true);
        }
        finally
        {
            _saveButton.IsEnabled = _rows.Count > 0;
        }
    }

    private void UpdateTmdbTokenSection()
        => _tmdbTokenSection.Visibility = _rows.Any(row => ScraperOf(row) is "tmdb_movie" or "tmdb_tv" or "tmdb_collection" or "auto")
            ? Visibility.Visible
            : Visibility.Collapsed;

    private static string ScraperOf(LibraryRow row)
        => ScraperOptions[Math.Max(0, row.ScraperBox.SelectedIndex)].Value;

    private void ShowStatus(string message, bool isError = false)
    {
        _statusText.Text = message;
        _statusText.Foreground = isError ? FluentTheme.Error : FluentTheme.TextSecondary;
    }
}
