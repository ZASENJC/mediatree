using System;
using System.Threading.Tasks;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Controls;

/// <summary>The fields and the "test connection" button for one server, shared by the first-run page and Settings.</summary>
internal sealed class ServerConnectionForm : IDisposable
{
    private static readonly MediaSourceKind[] Kinds = [MediaSourceKind.RemoteMediaTree, MediaSourceKind.Jellyfin, MediaSourceKind.Emby];

    private readonly ServerEditor _editor;
    private readonly StackPanel _view = new() { Spacing = 14, HorizontalAlignment = HorizontalAlignment.Stretch };
    private readonly ComboBox _kindBox = new() { Header = "服务器类型", HorizontalAlignment = HorizontalAlignment.Stretch };
    private readonly TextBox _nameBox = new() { Header = "名称（可以不填）", PlaceholderText = "例如：家里的 NAS" };
    private readonly TextBox _addressBox = new() { Header = "服务器地址" };
    private readonly TextBox _usernameBox = new() { Header = "用户名" };
    private readonly PasswordBox _passwordBox = new() { Header = "密码" };
    private readonly Button _testButton = new() { Content = "测试连接", MinWidth = 110 };
    private readonly Button _createAdminButton = new() { Content = "创建管理员并连接", MinWidth = 150, Visibility = Visibility.Collapsed };
    private readonly ProgressBar _progress = new() { IsIndeterminate = true, Visibility = Visibility.Collapsed };
    private readonly TextBlock _statusText = new() { TextWrapping = TextWrapping.Wrap, Visibility = Visibility.Collapsed, IsTextSelectionEnabled = true };

    public ServerConnectionForm(MediaSourceProfileRecord? editing = null)
    {
        _editor = new ServerEditor(editing);

        foreach (var kind in Kinds)
        {
            _kindBox.Items.Add(new ComboBoxItem { Content = kind.DisplayName() });
        }

        _kindBox.SelectionChanged += (_, _) => DescribeAddress();
        _kindBox.SelectedIndex = editing is null ? 0 : Math.Max(0, Array.IndexOf(Kinds, editing.Kind));
        if (editing is not null)
        {
            _kindBox.IsEnabled = false;
            _nameBox.Text = editing.DisplayName;
            _addressBox.Text = editing.Endpoint;
            _usernameBox.Text = _editor.SavedAccount?.Username ?? "";
            if (_editor.SavedAccount is not null)
            {
                _passwordBox.PlaceholderText = "不修改就留空";
            }
        }

        FluentTheme.ApplyComboBox(_kindBox);
        FluentTheme.ApplyTextInput(_nameBox);
        FluentTheme.ApplyTextInput(_addressBox);
        FluentTheme.ApplyTextInput(_usernameBox);
        FluentTheme.ApplyPasswordInput(_passwordBox);
        FluentTheme.ApplyButton(_testButton);
        FluentTheme.ApplyButton(_createAdminButton, FluentButtonStyle.Accent);
        FluentTheme.ApplyProgressBar(_progress);

        AutomationProperties.SetAutomationId(_kindBox, "ServerKind");
        AutomationProperties.SetAutomationId(_nameBox, "ServerName");
        AutomationProperties.SetAutomationId(_addressBox, "ServerAddress");
        AutomationProperties.SetAutomationId(_usernameBox, "ServerUsername");
        AutomationProperties.SetAutomationId(_passwordBox, "ServerPassword");
        AutomationProperties.SetAutomationId(_testButton, "ServerTest");
        AutomationProperties.SetAutomationId(_createAdminButton, "ServerCreateAdmin");
        AutomationProperties.SetAutomationId(_statusText, "ServerStatus");
        AutomationProperties.SetLiveSetting(_statusText, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Polite);

        _testButton.Click += async (_, _) => await TestAsync();
        _createAdminButton.Click += async (_, _) => await CreateAdminAsync();
        _addressBox.TextChanged += (_, _) => _createAdminButton.Visibility = Visibility.Collapsed;

        var actions = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
        actions.Children.Add(_testButton);
        actions.Children.Add(_createAdminButton);
        foreach (var child in new UIElement[] { _kindBox, _addressBox, _usernameBox, _passwordBox, _nameBox, actions, _progress, _statusText })
        {
            _view.Children.Add(child);
        }
    }

    public FrameworkElement View => _view;

    /// <summary>Raised after the "create administrator" button has saved a server; the other path is <see cref="SaveAsync"/>.</summary>
    public event EventHandler<MediaSourceProfileRecord>? SavedWithNewAdmin;

    /// <summary>Raised when Enter is pressed in a field.</summary>
    public event EventHandler? Submitted;

    public void FocusFirstEmptyField()
        => (_addressBox.Text.Length == 0 ? (Control)_addressBox : _usernameBox.Text.Length == 0 ? _usernameBox : _passwordBox).Focus(FocusState.Programmatic);

    public void UseAccount(MediaSourceCredentials account)
    {
        _usernameBox.Text = account.Username;
        _passwordBox.Password = account.Secret;
    }

    public void SubmitOnEnter()
    {
        foreach (var field in new Control[] { _addressBox, _usernameBox, _passwordBox, _nameBox })
        {
            field.KeyDown += (_, args) =>
            {
                if (args.Key == global::Windows.System.VirtualKey.Enter && _testButton.IsEnabled)
                {
                    args.Handled = true;
                    Submitted?.Invoke(this, EventArgs.Empty);
                }
            };
        }
    }

    public Task TestAsync()
        => RunAsync("正在测试连接…", async () => (await _editor.TestAsync(Read()), null));

    /// <summary>Tests and saves. Null means it was not saved and the form shows the reason.</summary>
    public Task<MediaSourceProfileRecord?> SaveAsync()
        => RunAsync("正在连接…", async () =>
        {
            var (result, saved) = await _editor.SaveAsync(Read());
            return (result, saved);
        });

    private async Task CreateAdminAsync()
    {
        var saved = await RunAsync("正在创建管理员…", async () =>
        {
            var (result, record) = await _editor.CreateAdminAsync(Read());
            return (result, record);
        });
        if (saved is not null)
        {
            SavedWithNewAdmin?.Invoke(this, saved);
        }
    }

    public void ShowStatus(string message, bool isError)
    {
        _statusText.Text = message;
        _statusText.Foreground = isError ? FluentTheme.Error : FluentTheme.Success;
        _statusText.Visibility = message.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private async Task<MediaSourceProfileRecord?> RunAsync(
        string busyText,
        Func<Task<(ConnectionTestResult Result, MediaSourceProfileRecord? Saved)>> action)
    {
        _testButton.IsEnabled = false;
        _createAdminButton.IsEnabled = false;
        _progress.Visibility = Visibility.Visible;
        _statusText.Foreground = FluentTheme.TextSecondary;
        _statusText.Text = busyText;
        _statusText.Visibility = Visibility.Visible;
        try
        {
            var (result, saved) = await action();
            var isError = !result.Succeeded && result.Outcome is not (ConnectionOutcome.NeedsAdmin or ConnectionOutcome.NeedsAccount);
            ShowStatus(result.Message, isError);
            _createAdminButton.Visibility = result.Outcome == ConnectionOutcome.NeedsAdmin
                || (result.Outcome == ConnectionOutcome.NeedsAccount && _createAdminButton.Visibility == Visibility.Visible)
                    ? Visibility.Visible
                    : Visibility.Collapsed;
            return saved;
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Server form action failed.");
            ShowStatus($"没有完成：{ex.Message}", isError: true);
            return null;
        }
        finally
        {
            _testButton.IsEnabled = true;
            _createAdminButton.IsEnabled = true;
            _progress.Visibility = Visibility.Collapsed;
        }
    }

    private ServerForm Read()
        => new(SelectedKind, _nameBox.Text, _addressBox.Text, _usernameBox.Text, _passwordBox.Password);

    private MediaSourceKind SelectedKind
        => Kinds[Math.Max(0, _kindBox.SelectedIndex)];

    private void DescribeAddress()
        => _addressBox.PlaceholderText = SelectedKind == MediaSourceKind.RemoteMediaTree
            ? "例如：192.168.1.10 或 https://media.example.com"
            : "例如：192.168.1.10:8096";

    public void Dispose()
    {
        _editor.Dispose();
    }
}
