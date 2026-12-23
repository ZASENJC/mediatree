using System;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Controls;

/// <summary>Says that the server is not answering, keeps checking, and offers to reload once it is back.</summary>
internal sealed class ConnectionBanner
{
    /// <summary>A single failed request followed by a good one is not worth a message.</summary>
    private static readonly TimeSpan ShowDelay = TimeSpan.FromSeconds(1.5);
    private static readonly TimeSpan CheckInterval = TimeSpan.FromSeconds(10);
    private static readonly TimeSpan HideDelay = TimeSpan.FromSeconds(8);

    private readonly Border _view = new() { Visibility = Visibility.Collapsed, Padding = new Thickness(18, 10, 18, 10) };
    private readonly TextBlock _text = new() { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
    private readonly Button _retryButton = FluentTheme.ApplyButton(new Button { MinWidth = 88 });
    private readonly Button _serverButton = FluentTheme.ApplyButton(new Button { Content = "修改或更换服务器" });
    private readonly DispatcherTimer _timer = new();
    private string _message = "";
    private bool _isOffline;
    private bool _isChecking;

    public ConnectionBanner()
    {
        var row = new Grid { ColumnSpacing = 10 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn(_retryButton, 1);
        Grid.SetColumn(_serverButton, 2);
        row.Children.Add(_text);
        row.Children.Add(_retryButton);
        row.Children.Add(_serverButton);
        _view.Child = row;

        AutomationProperties.SetAutomationId(_view, "ConnectionBanner");
        AutomationProperties.SetAutomationId(_retryButton, "ConnectionRetry");
        AutomationProperties.SetAutomationId(_serverButton, "ConnectionChangeServer");
        AutomationProperties.SetLiveSetting(_text, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Polite);

        _retryButton.Click += (_, _) =>
        {
            Hide();
            RetryRequested?.Invoke(this, EventArgs.Empty);
        };
        _serverButton.Click += (_, _) => AppServices.MainWindow?.ShowConnectPage(AppServices.Session.Source);
        _timer.Tick += OnTick;
    }

    public UIElement View => _view;

    public event EventHandler? RetryRequested;

    public void Attach()
    {
        AppServices.Session.LinkChanged -= OnLinkChanged;
        AppServices.Session.LinkChanged += OnLinkChanged;
    }

    public void Detach()
    {
        AppServices.Session.LinkChanged -= OnLinkChanged;
        _timer.Stop();
    }

    public void Hide()
    {
        _isOffline = false;
        _timer.Stop();
        _view.Visibility = Visibility.Collapsed;
    }

    private void OnLinkChanged(object? sender, ServerLinkChangedEventArgs args)
        => _view.DispatcherQueue.TryEnqueue(() =>
        {
            if (args.IsConnected)
            {
                ShowBackOnline();
            }
            else
            {
                NoteOffline(args.Message);
            }
        });

    private void NoteOffline(string message)
    {
        _message = message;
        if (_isOffline)
        {
            _text.Text = message;
            return;
        }

        _isOffline = true;
        StartTimer(ShowDelay);
    }

    private void ShowBackOnline()
    {
        var wasVisible = _isOffline && _view.Visibility == Visibility.Visible;
        _isOffline = false;
        _timer.Stop();
        if (wasVisible)
        {
            Show("已经重新连上服务器。", "刷新页面", FluentTheme.AccentSoft, canChangeServer: false);
            StartTimer(HideDelay);
        }
    }

    private async void OnTick(object? sender, object args)
    {
        if (!_isOffline)
        {
            Hide();
            return;
        }

        if (_view.Visibility != Visibility.Visible)
        {
            Show(_message, "重试", FluentTheme.Brush(0xFF, 0xF4, 0xCE), canChangeServer: true);
            StartTimer(CheckInterval);
            return;
        }

        if (_isChecking)
        {
            return;
        }

        _isChecking = true;
        try
        {
            // Any answer raises LinkChanged, which updates the banner.
            await AppServices.Media.Api.PingAsync();
        }
        catch (Exception)
        {
            // Still offline; the next tick asks again.
        }
        finally
        {
            _isChecking = false;
        }
    }

    private void Show(string message, string retryLabel, Microsoft.UI.Xaml.Media.Brush background, bool canChangeServer)
    {
        _text.Text = message;
        _text.Foreground = FluentTheme.TextPrimary;
        _retryButton.Content = retryLabel;
        _serverButton.Visibility = canChangeServer ? Visibility.Visible : Visibility.Collapsed;
        _view.Background = background;
        _view.Visibility = Visibility.Visible;
    }

    private void StartTimer(TimeSpan interval)
    {
        _timer.Stop();
        _timer.Interval = interval;
        _timer.Start();
    }
}
