using System;
using System.Diagnostics;
using MediaTree.Windows.Controls;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using MediaTree.Windows.Views;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WinRT.Interop;

namespace MediaTree.Windows;

public sealed partial class MainWindow : Window
{
    private const string DefaultWindowTitle = "MediaTree";
    private readonly Grid _root;
    private readonly Frame _rootFrame;
    private readonly Grid _loadingOverlay;
    private readonly TextBlock _titleText;
    private readonly TextBlock _statusText;
    private readonly ProgressBar _progress;
    private readonly StackPanel _startupActions;
    private AppWindow? _appWindow;
    private SignInPanel? _signIn;
    private bool _isFullScreen;
    private bool _startupStarted;

    public MainWindow()
    {
        ShellLogger.Info("Creating native main window.");
        Title = DefaultWindowTitle;
        AppServices.MainWindow = this;
        AppServices.Session.SessionExpired += OnSessionExpired;
        Closed += OnClosed;
        (_root, _rootFrame, _loadingOverlay, _titleText, _statusText, _progress, _startupActions) = BuildContent();
    }

    public void ShowAndBringToFront()
    {
        Activate();

        var hwnd = WindowNative.GetWindowHandle(this);
        ShellLogger.Info($"Main window activated. HWND=0x{hwnd.ToInt64():X}.");
        if (!_startupStarted)
        {
            _startupStarted = true;
            Start();
        }
    }

    /// <summary>Connects to the saved server in use, or asks for one.</summary>
    public void OpenActiveServer()
    {
        if (MediaSourceProfileStore.Load().Active is { } active)
        {
            OpenServer(active);
            return;
        }

        ShowConnectPage(editing: null);
    }

    /// <summary>Connects and shows the home page. Problems are explained on screen, with a way to continue.</summary>
    public async void OpenServer(MediaSourceProfileRecord server)
    {
        HideSignIn();
        ShowStatus("正在打开 MediaTree", $"正在连接“{server.DisplayName}”…", isBusy: true);
        try
        {
            await AppServices.Session.ConnectAsync(server);
            ShowHome(server);
        }
        catch (MediaServerException ex) when (ex.Kind == ServerErrorKind.Unauthorized)
        {
            ShellLogger.Info("The saved account was refused; asking the user to sign in.");
            AppServices.Session.OpenSignedOut(server);
            ShowSignIn();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Connecting to the server failed.");
            ShowConnectionFailure(server, ex);
        }
    }

    public void ShowConnectPage(MediaSourceProfileRecord? editing)
    {
        HideSignIn();
        _loadingOverlay.Visibility = Visibility.Collapsed;
        Navigate(typeof(ConnectPage), editing);
    }

    /// <summary>Asks for the password on top of the current page, which is still there afterwards.</summary>
    public void ShowSignIn()
    {
        if (_signIn is not null || AppServices.Session.Source is not { } server)
        {
            return;
        }

        SetFullScreen(false);
        _signIn = new SignInPanel(server.DisplayName, AppServices.Session.SavedUsername);
        _signIn.SignedIn += (_, _) =>
        {
            HideSignIn();
            if (_rootFrame.Content is ShellPage shell)
            {
                shell.ReloadCurrentPage();
                return;
            }

            ShowHome(server);
        };
        _signIn.ChangeServerRequested += (_, _) => ShowConnectPage(server);
        _root.Children.Add(_signIn.View);
    }

    public void SetFullScreen(bool enabled)
    {
        var appWindow = GetAppWindow();
        if (enabled == _isFullScreen)
        {
            return;
        }

        appWindow.SetPresenter(enabled ? AppWindowPresenterKind.FullScreen : AppWindowPresenterKind.Overlapped);
        _isFullScreen = enabled;
    }

    public void SetPlaybackWindowTitle(string? title, bool paused)
    {
        if (string.IsNullOrWhiteSpace(title))
        {
            RestoreDefaultWindowTitle();
            return;
        }

        var playbackTitle = title.Trim();
        Title = $"{(paused ? "⏸" : "▶")} {playbackTitle} - {DefaultWindowTitle}";
    }

    public void RestoreDefaultWindowTitle()
    {
        Title = DefaultWindowTitle;
    }

    private void Start()
    {
        try
        {
            if (!UiPreferenceStore.Load().LegacyDataNoticeSeen && LegacyLocalData.Find().Count > 0)
            {
                _loadingOverlay.Visibility = Visibility.Collapsed;
                Navigate(typeof(LegacyDataPage), null);
                return;
            }

            OpenActiveServer();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Native main window startup failed.");
            ShowStatus("MediaTree 没能启动", ex.Message, isBusy: false);
            AddStartupAction("再试一次", "StartupRetryButton", Start, FluentButtonStyle.Accent);
            AddStartupAction("查看日志", "StartupOpenLogs", OpenLogsDirectory);
        }
    }

    private void ShowHome(MediaSourceProfileRecord server)
    {
        MediaSourceProfileStore.SetActive(server.Id);
        _loadingOverlay.Visibility = Visibility.Collapsed;
        Navigate(typeof(ShellPage), null);
    }

    private void Navigate(Type page, object? parameter)
    {
        _rootFrame.Navigate(page, parameter);
        _rootFrame.BackStack.Clear();
    }

    private void HideSignIn()
    {
        if (_signIn is not null)
        {
            _root.Children.Remove(_signIn.View);
            _signIn = null;
        }
    }

    private void OnSessionExpired(object? sender, EventArgs args)
        => DispatcherQueue.TryEnqueue(() =>
        {
            // A running video keeps playing; the player asks for the password itself once it really needs it.
            if (_rootFrame.Content is ShellPage { IsPlayerOpen: false })
            {
                ShowSignIn();
            }
        });

    private void ShowConnectionFailure(MediaSourceProfileRecord server, Exception error)
    {
        ShowStatus($"连不上“{server.DisplayName}”", error.Message, isBusy: false);
        AddStartupAction("再试一次", "StartupRetryButton", () => OpenServer(server), FluentButtonStyle.Accent);
        AddStartupAction("修改或更换服务器", "StartupChangeServer", () => ShowConnectPage(server));
        AddStartupAction("查看日志", "StartupOpenLogs", OpenLogsDirectory);
    }

    private void ShowStatus(string title, string message, bool isBusy)
    {
        _titleText.Text = title;
        _statusText.Text = message;
        _progress.Visibility = isBusy ? Visibility.Visible : Visibility.Collapsed;
        _startupActions.Children.Clear();
        _loadingOverlay.Visibility = Visibility.Visible;
    }

    private void AddStartupAction(string label, string automationId, Action action, FluentButtonStyle style = FluentButtonStyle.Standard)
    {
        var button = FluentTheme.ApplyButton(new Button { Content = label, MinWidth = 92 }, style);
        AutomationProperties.SetAutomationId(button, automationId);
        button.Click += (_, _) => action();
        _startupActions.Children.Add(button);
    }

    private AppWindow GetAppWindow()
    {
        if (_appWindow is not null)
        {
            return _appWindow;
        }

        var hwnd = WindowNative.GetWindowHandle(this);
        var windowId = Win32Interop.GetWindowIdFromWindow(hwnd);
        _appWindow = AppWindow.GetFromWindowId(windowId);
        return _appWindow;
    }

    private (Grid root, Frame rootFrame, Grid loadingOverlay, TextBlock titleText, TextBlock statusText, ProgressBar progress, StackPanel startupActions) BuildContent()
    {
        var root = new Grid
        {
            Background = FluentTheme.Canvas,
            RequestedTheme = ElementTheme.Light,
        };

        var rootFrame = new Frame();
        AutomationProperties.SetAutomationId(rootFrame, "RootFrame");
        root.Children.Add(rootFrame);

        var loadingOverlay = new Grid
        {
            Background = FluentTheme.Canvas,
            Visibility = Visibility.Visible,
        };
        AutomationProperties.SetAutomationId(loadingOverlay, "StartupOverlay");

        var stack = new StackPanel
        {
            HorizontalAlignment = HorizontalAlignment.Stretch,
            MaxWidth = 480,
            Spacing = 14,
        };

        var titleText = FluentTheme.Title("正在打开 MediaTree", 24);
        titleText.HorizontalAlignment = HorizontalAlignment.Stretch;
        titleText.TextAlignment = TextAlignment.Center;
        AutomationProperties.SetAutomationId(titleText, "StartupTitle");
        stack.Children.Add(titleText);

        var statusText = new TextBlock
        {
            Text = "请稍候…",
            Foreground = FluentTheme.TextSecondary,
            TextAlignment = TextAlignment.Center,
            TextWrapping = TextWrapping.Wrap,
            HorizontalAlignment = HorizontalAlignment.Stretch,
        };
        AutomationProperties.SetAutomationId(statusText, "StartupStatusText");
        stack.Children.Add(statusText);

        var progress = FluentTheme.ApplyProgressBar(new ProgressBar { IsIndeterminate = true });
        stack.Children.Add(progress);

        var startupActions = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            HorizontalAlignment = HorizontalAlignment.Center,
            Spacing = 10,
        };
        stack.Children.Add(startupActions);

        loadingOverlay.Children.Add(FluentTheme.CenteredCard(stack, maxWidth: 540, padding: new Thickness(30)));
        root.Children.Add(loadingOverlay);
        Content = root;

        return (root, rootFrame, loadingOverlay, titleText, statusText, progress, startupActions);
    }

    private static void OpenLogsDirectory()
    {
        AppPaths.EnsureLogsDirectory();
        Process.Start(new ProcessStartInfo
        {
            FileName = AppPaths.LogsDirectory,
            UseShellExecute = true,
        });
    }

    private void OnClosed(object sender, WindowEventArgs args)
    {
        AppServices.Session.SessionExpired -= OnSessionExpired;
        AppServices.Session.Dispose();
    }
}
