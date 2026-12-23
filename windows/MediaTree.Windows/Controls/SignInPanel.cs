using System;
using System.Threading.Tasks;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;

namespace MediaTree.Windows.Controls;

/// <summary>Covers the window while the server needs a password. Whatever is behind it stays as it was.</summary>
internal sealed class SignInPanel
{
    private readonly TextBox _usernameBox = new() { Header = "用户名" };
    private readonly PasswordBox _passwordBox = new() { Header = "密码" };
    private readonly TextBlock _errorText = new() { TextWrapping = TextWrapping.Wrap, Visibility = Visibility.Collapsed };
    private readonly Button _submitButton = new() { Content = "登录", MinWidth = 110 };

    public SignInPanel(string serverName, string username)
    {
        var stack = new StackPanel { Spacing = 16, HorizontalAlignment = HorizontalAlignment.Stretch };
        stack.Children.Add(FluentTheme.Title("需要重新登录", 28));
        stack.Children.Add(FluentTheme.Body($"“{serverName}”不接受保存的账号了，可能是密码改过。登录后会回到刚才的页面。", 14));

        _usernameBox.Text = username;
        FluentTheme.ApplyTextInput(_usernameBox);
        FluentTheme.ApplyPasswordInput(_passwordBox);
        _usernameBox.KeyDown += OnKeyDown;
        _passwordBox.KeyDown += OnKeyDown;
        AutomationProperties.SetAutomationId(_usernameBox, "LoginUsername");
        AutomationProperties.SetAutomationId(_passwordBox, "LoginPassword");
        stack.Children.Add(_usernameBox);
        stack.Children.Add(_passwordBox);

        _errorText.Foreground = FluentTheme.Error;
        AutomationProperties.SetAutomationId(_errorText, "LoginError");
        stack.Children.Add(_errorText);

        FluentTheme.ApplyButton(_submitButton, FluentButtonStyle.Accent);
        AutomationProperties.SetAutomationId(_submitButton, "LoginSubmit");
        _submitButton.Click += async (_, _) => await SubmitAsync();
        var otherServerButton = FluentTheme.ApplyButton(new Button { Content = "修改或更换服务器" });
        AutomationProperties.SetAutomationId(otherServerButton, "LoginChangeServer");
        otherServerButton.Click += (_, _) => ChangeServerRequested?.Invoke(this, EventArgs.Empty);
        var actions = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
        actions.Children.Add(_submitButton);
        actions.Children.Add(otherServerButton);
        stack.Children.Add(actions);

        View = new Grid { Background = FluentTheme.Canvas, RequestedTheme = ElementTheme.Light };
        View.Children.Add(FluentTheme.CenteredCard(stack, maxWidth: 480, padding: new Thickness(28)));
        AutomationProperties.SetAutomationId(View, "LoginPanel");
        View.Loaded += (_, _) => (_usernameBox.Text.Length == 0 ? (Control)_usernameBox : _passwordBox).Focus(FocusState.Programmatic);
    }

    public Grid View { get; }

    public event EventHandler? SignedIn;

    public event EventHandler? ChangeServerRequested;

    private async void OnKeyDown(object sender, KeyRoutedEventArgs args)
    {
        if (args.Key == global::Windows.System.VirtualKey.Enter)
        {
            args.Handled = true;
            await SubmitAsync();
        }
    }

    private async Task SubmitAsync()
    {
        if (!_submitButton.IsEnabled)
        {
            return;
        }

        _submitButton.IsEnabled = false;
        _errorText.Visibility = Visibility.Collapsed;
        try
        {
            await AppServices.Session.SignInAsync(_usernameBox.Text.Trim(), _passwordBox.Password);
            SignedIn?.Invoke(this, EventArgs.Empty);
        }
        catch (Exception ex)
        {
            _errorText.Text = ex.Message;
            _errorText.Visibility = Visibility.Visible;
        }
        finally
        {
            _submitButton.IsEnabled = true;
        }
    }
}
