using System;
using System.Collections.Generic;
using System.Threading.Tasks;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>Lays out the settings cards; each card lives in Views/Settings.</summary>
public sealed partial class SettingsPage : Page
{
    private const double ColumnMinWidth = 340;
    private const double ColumnMaxWidth = 460;
    private const double Gap = 18;

    private readonly List<SettingsSection> _sections = [];
    private readonly Grid _columns = new() { ColumnSpacing = Gap, HorizontalAlignment = HorizontalAlignment.Left };

    public SettingsPage()
    {
        AutomationProperties.SetAutomationId(this, "SettingsPage");
        _sections.Add(new ServersSection());
        if (AppServices.SupportsMediaTreeLibraryManagement)
        {
            _sections.Add(new LibrarySection());
            _sections.Add(new TmdbSection());
            _sections.Add(new BackupSection());
            _sections.Add(new AccountSection());
            _sections.Add(new ServerUpdateSection());
        }

        _sections.Add(new ClientUpdateSection());
        _sections.Add(new PreferencesSection());

        var root = new StackPanel { Spacing = 22, Background = FluentTheme.Canvas, RequestedTheme = ElementTheme.Light };
        root.Children.Add(FluentTheme.Title("设置", 34));
        if (!AppServices.SupportsMediaTreeLibraryManagement)
        {
            root.Children.Add(FluentTheme.Body("现在连接的是 Jellyfin 或 Emby。媒体库、备份和更新请在它自己的管理页面里操作。", 14));
        }

        root.Children.Add(_columns);
        var scrollViewer = new ScrollViewer
        {
            Content = root,
            HorizontalScrollMode = ScrollMode.Disabled,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
        };
        scrollViewer.SizeChanged += (_, args) =>
        {
            root.Padding = FluentTheme.SpaciousPagePadding(args.NewSize.Width);
            ArrangeCards(args.NewSize.Width - root.Padding.Left - root.Padding.Right);
        };
        Content = scrollViewer;
        Loaded += OnLoaded;
        Unloaded += (_, _) => _sections.ForEach(section => section.Stop());
    }

    private async void OnLoaded(object sender, RoutedEventArgs args)
    {
        // Sections report their own errors, so one slow or failing request does not hold up the rest.
        await Task.WhenAll(_sections.ConvertAll(LoadAsync));
    }

    private static async Task LoadAsync(SettingsSection section)
    {
        try
        {
            await section.LoadAsync();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, $"{section.GetType().Name} failed to load.");
        }
    }

    private void ArrangeCards(double width)
    {
        var count = Math.Clamp((int)((width + Gap) / (ColumnMinWidth + Gap)), 1, _sections.Count);
        var columnWidth = Math.Clamp((width - (count - 1) * Gap) / count, 0, ColumnMaxWidth);
        if (_columns.ColumnDefinitions.Count != count)
        {
            foreach (var child in _columns.Children)
            {
                ((StackPanel)child).Children.Clear();
            }

            _columns.Children.Clear();
            _columns.ColumnDefinitions.Clear();
            var perColumn = (int)Math.Ceiling(_sections.Count / (double)count);
            for (var i = 0; i < count; i++)
            {
                _columns.ColumnDefinitions.Add(new ColumnDefinition());
                var stack = new StackPanel { Spacing = Gap };
                Grid.SetColumn(stack, i);
                _columns.Children.Add(stack);
            }

            for (var i = 0; i < _sections.Count; i++)
            {
                ((StackPanel)_columns.Children[i / perColumn]).Children.Add(_sections[i].Card);
            }
        }

        foreach (var column in _columns.ColumnDefinitions)
        {
            column.Width = new GridLength(columnWidth);
        }
    }
}
