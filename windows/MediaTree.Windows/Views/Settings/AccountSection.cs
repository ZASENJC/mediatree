using System;
using System.Threading.Tasks;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>Changes the administrator account on the server itself.</summary>
internal sealed class AccountSection : SettingsSection
{
    private const int MinimumPasswordLength = 8;
    private readonly PasswordBox _currentPasswordBox = PasswordInput("当前密码", "SettingsCurrentPassword");
    private readonly TextBox _usernameBox = TextInput("新用户名", "SettingsNewUsername");
    private readonly PasswordBox _passwordBox = PasswordInput("新密码（至少 8 位）", "SettingsNewPassword");
    private readonly PasswordBox _repeatBox = PasswordInput("再输入一次新密码", "SettingsRepeatPassword");

    public AccountSection()
        : base("服务器账号", "SettingsAccountCard")
    {
        Body.Children.Add(FluentTheme.Body("修改后，其他设备和网页要用新账号重新登录。", 13));
        _usernameBox.PlaceholderText = "不修改就留空";
        Body.Children.Add(_currentPasswordBox);
        Body.Children.Add(_usernameBox);
        Body.Children.Add(_passwordBox);
        Body.Children.Add(_repeatBox);
        var actions = Row();
        AddButton(actions, "修改账号", "SettingsChangeAccount", ChangeAsync, FluentButtonStyle.Accent);
        Body.Children.Add(actions);
        AddStatusLine();
    }

    private async Task ChangeAsync()
    {
        if (_currentPasswordBox.Password.Length == 0)
        {
            ShowStatus("请输入当前密码。", isError: true);
            return;
        }

        if (_passwordBox.Password.Length < MinimumPasswordLength || _passwordBox.Password != _repeatBox.Password)
        {
            ShowStatus(_passwordBox.Password.Length < MinimumPasswordLength ? "新密码至少要 8 位。" : "两次输入的新密码不一样。", isError: true);
            return;
        }

        await AppServices.Session.ChangeAccountAsync(_currentPasswordBox.Password, _usernameBox.Text, _passwordBox.Password);
        _currentPasswordBox.Password = "";
        _usernameBox.Text = "";
        _passwordBox.Password = "";
        _repeatBox.Password = "";
        ShowStatus("账号已修改，这个程序会用新账号登录。");
    }
}
