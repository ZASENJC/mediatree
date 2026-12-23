using System;
using System.Linq;
using MediaTree.Windows.Controls;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

namespace MediaTree.Windows.Views;

/// <summary>Asks for a server. The parameter is the saved server to correct, or null for a new one.</summary>
public sealed partial class ConnectPage : Page
{
    private ServerConnectionForm? _form;
    private Button? _connectButton;

    protected override void OnNavigatedTo(NavigationEventArgs args)
    {
        base.OnNavigatedTo(args);
        BuildContent(args.Parameter as MediaSourceProfileRecord);
    }

    protected override void OnNavigatedFrom(NavigationEventArgs args)
    {
        _form?.Dispose();
        base.OnNavigatedFrom(args);
    }

    private void BuildContent(MediaSourceProfileRecord? editing)
    {
        AutomationProperties.SetAutomationId(this, "ConnectPage");
        _form?.Dispose();
        _form = new ServerConnectionForm(editing);
        _form.SubmitOnEnter();
        _form.Submitted += (_, _) => Connect();
        _form.SavedWithNewAdmin += (_, saved) => AppServices.MainWindow?.OpenServer(saved);

        var stack = new StackPanel { Spacing = 16, HorizontalAlignment = HorizontalAlignment.Stretch };
        stack.Children.Add(FluentTheme.Title(editing is null ? "连接到你的服务器" : $"修改“{editing.DisplayName}”", 28));
        stack.Children.Add(FluentTheme.Body(
            editing is null
                ? "影片和资料都在 MediaTree 服务器上，这个程序负责浏览和播放。填好服务器的地址和账号就可以开始。"
                : "服务器换了地址或账号时，在这里改好再连接。",
            14));

        var oldAccount = editing is null && LegacyLocalData.Find().Count > 0 ? LegacyLocalData.LoadAccount() : null;
        if (oldAccount is not null)
        {
            var useOldAccount = FluentTheme.ApplyButton(new Button { Content = "填入旧版保存的账号" });
            AutomationProperties.SetAutomationId(useOldAccount, "ConnectUseOldAccount");
            useOldAccount.Click += (_, _) => _form.UseAccount(oldAccount);
            stack.Children.Add(FluentTheme.Body("如果服务器用的是从这台电脑搬过去的旧数据，登录账号就是旧版自动保存的那个。", 13));
            stack.Children.Add(useOldAccount);
        }

        stack.Children.Add(_form.View);

        _connectButton = FluentTheme.ApplyButton(new Button { Content = "连接", MinWidth = 120 }, FluentButtonStyle.Accent);
        AutomationProperties.SetAutomationId(_connectButton, "ConnectSubmit");
        _connectButton.Click += (_, _) => Connect();
        stack.Children.Add(_connectButton);
        AddOtherServers(stack, editing);

        var root = new Grid { Background = FluentTheme.Canvas, RequestedTheme = ElementTheme.Light };
        root.Children.Add(new ScrollViewer
        {
            Content = FluentTheme.CenteredCard(stack, maxWidth: 560, padding: new Thickness(28)),
            Padding = new Thickness(20),
        });
        Content = root;
        Loaded += (_, _) => _form.FocusFirstEmptyField();
    }

    private static void AddOtherServers(StackPanel stack, MediaSourceProfileRecord? editing)
    {
        var others = MediaSourceProfileStore.Load().Sources.Where(source => source.Id != editing?.Id).ToList();
        if (others.Count == 0)
        {
            return;
        }

        stack.Children.Add(FluentTheme.Body("或者改用已经保存的服务器：", 13));
        foreach (var other in others)
        {
            var button = FluentTheme.ApplyButton(new Button
            {
                Content = $"{other.DisplayName}（{other.Endpoint}）",
                HorizontalAlignment = HorizontalAlignment.Stretch,
                HorizontalContentAlignment = HorizontalAlignment.Left,
            });
            button.Click += (_, _) => AppServices.MainWindow?.OpenServer(other);
            stack.Children.Add(button);
        }
    }

    private async void Connect()
    {
        if (_form is null || _connectButton is not { IsEnabled: true } button)
        {
            return;
        }

        button.IsEnabled = false;
        try
        {
            if (await _form.SaveAsync() is { } saved)
            {
                AppServices.MainWindow?.OpenServer(saved);
            }
        }
        finally
        {
            button.IsEnabled = true;
        }
    }
}
