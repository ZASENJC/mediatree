using System;
using MediaTree.Windows.Controls;
using MediaTree.Windows.Models;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Navigation;

namespace MediaTree.Windows.Views;

public sealed partial class ShellPage : Page
{
    public static ShellPage? Current { get; private set; }

    private readonly Frame _contentFrame;
    private readonly Button _browseButton;
    private readonly Button _favoritesButton;
    private readonly Grid _globalOverlayHost;
    private readonly Button _homeButton;
    private readonly Border _navigationHost;
    private readonly ColumnDefinition _navigationColumn;
    private readonly Button _settingsButton;
    private readonly Button _updateIndicatorButton;
    private readonly ConnectionBanner _connectionBanner;
    private readonly RowDefinition _connectionBannerRow = new() { Height = GridLength.Auto };
    private object? _currentParameter;
    private bool _hasLibrary;
    private bool _initialNavigationCompleted;
    private bool _isCompactNavigation;
    private bool _navigationChromeVisible = true;

    public ShellPage()
    {
        (_contentFrame, _homeButton, _browseButton, _favoritesButton, _settingsButton, _updateIndicatorButton, _navigationHost, _navigationColumn, _globalOverlayHost, _connectionBanner) = BuildContent();
        Current = this;
        Loaded += OnLoaded;
        Unloaded += (_, _) => _connectionBanner.Detach();
        _connectionBanner.RetryRequested += (_, _) => ReloadCurrentPage();
        _contentFrame.Navigated += (_, args) => _currentParameter = args.Parameter;
    }

    public bool IsPlayerOpen => _contentFrame.Content is PlayerPage;

    public void NavigateToSetup()
    {
        ShellLogger.Info("Navigating shell content to setup page.");
        _contentFrame.Navigate(typeof(SetupPage));
        ShellLogger.Info("Setup page navigation requested.");
    }

    public void NavigateToLibrary()
    {
        _ = NavigateToHomeAsync();
    }

    public void ReloadActiveMediaSource()
    {
        _hasLibrary = false;
        _connectionBanner.Hide();
        ForgetCachedPages();
        NavigateToPage(typeof(LibraryPage), _homeButton, forceReload: true);
        _contentFrame.BackStack.Clear();
        _ = RefreshUpdateIndicatorAsync();
    }

    /// <summary>Loads the current page again, for example after signing in or once the server is back.</summary>
    public void ReloadCurrentPage()
    {
        if (_contentFrame.Content is PlayerPage player)
        {
            player.RetryAfterProblem();
            return;
        }

        if (_contentFrame.CurrentSourcePageType is not { } page)
        {
            NavigateToLibrary();
            return;
        }

        ForgetCachedPages();
        _contentFrame.Navigate(page, _currentParameter);
        if (_contentFrame.BackStack.Count > 0)
        {
            _contentFrame.BackStack.RemoveAt(_contentFrame.BackStack.Count - 1);
        }
    }

    private void ForgetCachedPages()
    {
        var size = _contentFrame.CacheSize;
        _contentFrame.CacheSize = 0;
        _contentFrame.CacheSize = size;
    }

    public void NavigateToMovie(int movieId)
    {
        _contentFrame.Navigate(typeof(MovieDetailPage), new MovieNavigationParameter(movieId));
    }

    public void NavigateToPlayer(int movieId)
    {
        _contentFrame.Navigate(typeof(PlayerPage), new PlayerNavigationParameter(movieId));
    }

    public void NavigateToFolder(string folderPath, string mediaRoot, string title)
    {
        _contentFrame.Navigate(typeof(FolderPage), new FolderNavigationParameter(folderPath, mediaRoot, title));
    }

    public void GoBackOrLibrary()
    {
        RemoveTopPlayerPagesFromBackStack();

        if (_contentFrame.CanGoBack)
        {
            _contentFrame.GoBack();
            return;
        }

        NavigateToLibrary();
    }

    public void SetNavigationChromeVisible(bool visible)
    {
        _navigationChromeVisible = visible;
        _connectionBannerRow.Height = visible ? GridLength.Auto : new GridLength(0);
        _navigationHost.Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
        _navigationColumn.Width = visible ? new GridLength(_isCompactNavigation ? 88 : 248) : new GridLength(0);
    }

    public void ShowGlobalOverlay(UIElement overlay)
    {
        _globalOverlayHost.Children.Clear();
        _globalOverlayHost.Children.Add(overlay);
        _globalOverlayHost.Visibility = Visibility.Visible;
        _globalOverlayHost.IsHitTestVisible = true;
    }

    public void CloseGlobalOverlay(UIElement? overlay)
    {
        if (overlay is null)
        {
            _globalOverlayHost.Children.Clear();
        }
        else
        {
            _globalOverlayHost.Children.Remove(overlay);
        }

        if (_globalOverlayHost.Children.Count == 0)
        {
            _globalOverlayHost.Visibility = Visibility.Collapsed;
            _globalOverlayHost.IsHitTestVisible = false;
        }
    }

    private void RemoveTopPlayerPagesFromBackStack()
    {
        while (_contentFrame.BackStack.Count > 0)
        {
            var lastIndex = _contentFrame.BackStack.Count - 1;
            if (_contentFrame.BackStack[lastIndex].SourcePageType != typeof(PlayerPage))
            {
                return;
            }

            _contentFrame.BackStack.RemoveAt(lastIndex);
        }
    }

    private async void OnLoaded(object sender, RoutedEventArgs args)
    {
        _connectionBanner.Attach();
        _ = RefreshUpdateIndicatorAsync();

        if (_initialNavigationCompleted)
        {
            return;
        }

        _initialNavigationCompleted = true;
        await NavigateToHomeAsync();
    }

    private (Frame contentFrame, Button homeButton, Button browseButton, Button favoritesButton, Button settingsButton, Button updateIndicatorButton, Border navigationHost, ColumnDefinition navigationColumn, Grid globalOverlayHost, ConnectionBanner connectionBanner) BuildContent()
    {
        AutomationProperties.SetAutomationId(this, "ShellPage");

        var root = new Grid
        {
            Background = FluentTheme.Canvas,
            RequestedTheme = ElementTheme.Light,
        };
        var navigationColumn = new ColumnDefinition { Width = new GridLength(248) };
        root.ColumnDefinitions.Add(navigationColumn);
        root.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        var navigationHost = new Border
        {
            Background = FluentTheme.Layer,
            BorderBrush = FluentTheme.Border,
            BorderThickness = new Thickness(0, 0, 1, 0),
            Padding = new Thickness(18, 22, 18, 18),
        };
        AutomationProperties.SetAutomationId(navigationHost, "ShellNavigation");

        var navigation = new StackPanel { Spacing = 8 };
        var brandRow = new Grid
        {
            ColumnSpacing = 10,
            Margin = new Thickness(8, 0, 8, 18),
        };
        brandRow.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        brandRow.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        brandRow.Children.Add(new TextBlock
        {
            Text = "MediaTree",
            FontSize = 24,
            FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
            Foreground = FluentTheme.TextPrimary,
            VerticalAlignment = VerticalAlignment.Center,
        });
        var updateIndicatorButton = CreateUpdateIndicatorButton();
        Grid.SetColumn(updateIndicatorButton, 1);
        brandRow.Children.Add(updateIndicatorButton);
        navigation.Children.Add(brandRow);

        var homeButton = CreateNavigationButton("首页", "NavHome");
        homeButton.Click += (_, _) => _ = NavigateToHomeAsync();
        navigation.Children.Add(homeButton);

        var browseButton = CreateNavigationButton("浏览", "NavBrowse");
        browseButton.Click += (_, _) => _ = NavigateToBrowseAsync();
        navigation.Children.Add(browseButton);

        var favoritesButton = CreateNavigationButton("收藏", "NavFavorites");
        favoritesButton.Click += (_, _) => _ = NavigateToFavoritesAsync();
        navigation.Children.Add(favoritesButton);

        var settingsButton = CreateNavigationButton("设置", "NavSettings");
        settingsButton.Click += (_, _) => NavigateToPage(typeof(SettingsPage), settingsButton);
        updateIndicatorButton.Click += (_, _) => NavigateToPage(typeof(SettingsPage), settingsButton);
        navigation.Children.Add(settingsButton);

        navigationHost.Child = navigation;
        root.Children.Add(navigationHost);

        var contentFrame = new Frame();
        AutomationProperties.SetAutomationId(contentFrame, "ContentFrame");
        var contentArea = new Grid();
        contentArea.RowDefinitions.Add(_connectionBannerRow);
        contentArea.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        var connectionBanner = new ConnectionBanner();
        contentArea.Children.Add(connectionBanner.View);
        Grid.SetRow(contentFrame, 1);
        contentArea.Children.Add(contentFrame);
        Grid.SetColumn(contentArea, 1);
        root.Children.Add(contentArea);

        var globalOverlayHost = new Grid
        {
            Visibility = Visibility.Collapsed,
            IsHitTestVisible = false,
        };
        AutomationProperties.SetAutomationId(globalOverlayHost, "ShellGlobalOverlayHost");
        Grid.SetColumnSpan(globalOverlayHost, 2);
        root.Children.Add(globalOverlayHost);

        root.SizeChanged += (_, args) =>
        {
            _isCompactNavigation = args.NewSize.Width < 900;
            navigationHost.Padding = _isCompactNavigation ? new Thickness(10, 18, 10, 14) : new Thickness(18, 22, 18, 18);
            if (_navigationChromeVisible)
            {
                navigationColumn.Width = new GridLength(_isCompactNavigation ? 88 : 248);
            }
        };

        Content = root;
        return (contentFrame, homeButton, browseButton, favoritesButton, settingsButton, updateIndicatorButton, navigationHost, navigationColumn, globalOverlayHost, connectionBanner);
    }

    private static Button CreateUpdateIndicatorButton()
    {
        var icon = new FontIcon
        {
            Glyph = "\uE895",
            FontFamily = new FontFamily("Segoe MDL2 Assets"),
            FontSize = 14,
            Foreground = FluentTheme.Accent,
        };

        var button = new Button
        {
            Content = icon,
            Width = 34,
            Height = 34,
            MinWidth = 34,
            MinHeight = 34,
            Padding = new Thickness(0),
            CornerRadius = new CornerRadius(17),
            Background = FluentTheme.AccentSoft,
            BorderBrush = FluentTheme.AccentSoft,
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Center,
            Visibility = Visibility.Collapsed,
        };
        AutomationProperties.SetAutomationId(button, "NavUpdateIndicator");
        AutomationProperties.SetName(button, "发现新版本");
        ToolTipService.SetToolTip(button, "发现新版本");
        return button;
    }

    private async System.Threading.Tasks.Task RefreshUpdateIndicatorAsync()
    {
        try
        {
            var result = await AppServices.Media.Updates.CheckForUpdatesAsync();
            _updateIndicatorButton.Visibility = UpdateIndicatorState.ShouldShow(result)
                ? Visibility.Visible
                : Visibility.Collapsed;
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to refresh shell update indicator.");
            _updateIndicatorButton.Visibility = Visibility.Collapsed;
        }
    }

    private static Button CreateNavigationButton(string label, string automationId)
    {
        var labelBlock = new TextBlock
        {
            Text = label,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = FluentTheme.TextPrimary,
        };

        var button = new Button
        {
            Content = labelBlock,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Left,
        };
        FluentTheme.ApplyButton(button, FluentButtonStyle.Subtle);
        AutomationProperties.SetAutomationId(button, automationId);
        return button;
    }

    private System.Threading.Tasks.Task NavigateToHomeAsync() => NavigateToLibraryPageAsync(typeof(LibraryPage), _homeButton);

    private System.Threading.Tasks.Task NavigateToBrowseAsync() => NavigateToLibraryPageAsync(typeof(BrowsePage), _browseButton);

    private System.Threading.Tasks.Task NavigateToFavoritesAsync() => NavigateToLibraryPageAsync(typeof(FavoritesPage), _favoritesButton);

    /// <summary>Opens a page that needs a library. Only a clear answer from the server leads to the setup page instead.</summary>
    private async System.Threading.Tasks.Task NavigateToLibraryPageAsync(Type page, Button button)
    {
        SelectButton(button);
        if (!_hasLibrary)
        {
            try
            {
                _hasLibrary = !(await AppServices.Media.Library.GetSetupStatusAsync()).NeedsSetup;
                if (!_hasLibrary)
                {
                    NavigateToPage(typeof(SetupRequiredPage), button);
                    return;
                }
            }
            catch (Exception ex)
            {
                // The page itself shows what is wrong and can be reloaded.
                ShellLogger.Error(ex, "Could not check whether the server has a library.");
            }
        }

        NavigateToPage(page, button);
    }

    private void NavigateToPage(Type page, Button selectedButton, bool forceReload = false)
    {
        SelectButton(selectedButton);
        if (forceReload)
        {
            _contentFrame.Navigate(page);
            return;
        }

        if (_contentFrame.CurrentSourcePageType == page)
        {
            return;
        }

        if (TryGoBackToPage(page))
        {
            return;
        }

        _contentFrame.Navigate(page);
    }

    private bool TryGoBackToPage(Type page)
    {
        for (var index = _contentFrame.BackStack.Count - 1; index >= 0; index--)
        {
            if (_contentFrame.BackStack[index].SourcePageType == page)
            {
                for (var backIndex = _contentFrame.BackStack.Count - 1; backIndex > index; backIndex--)
                {
                    _contentFrame.BackStack.RemoveAt(backIndex);
                }

                _contentFrame.GoBack();
                return true;
            }
        }

        return false;
    }

    private void SelectButton(Button selectedButton)
    {
        foreach (var button in new[] { _homeButton, _browseButton, _favoritesButton, _settingsButton })
        {
            var selected = button == selectedButton;
            button.Background = selected ? FluentTheme.AccentSoft : new SolidColorBrush(Microsoft.UI.Colors.Transparent);
            button.BorderBrush = selected ? FluentTheme.AccentSoft : new SolidColorBrush(Microsoft.UI.Colors.Transparent);
        }
    }
}
