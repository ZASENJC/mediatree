using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

public sealed partial class SetupRequiredPage : Page
{
    public SetupRequiredPage()
    {
        BuildContent();
    }

    private void BuildContent()
    {
        AutomationProperties.SetAutomationId(this, "SetupRequiredPage");

        var root = new Grid
        {
            Padding = new Thickness(40),
            Background = FluentTheme.Canvas,
            RequestedTheme = ElementTheme.Light,
        };
        root.SizeChanged += (_, args) => root.Padding = FluentTheme.SpaciousPagePadding(args.NewSize.Width);

        var stack = new StackPanel
        {
            Spacing = 16,
            HorizontalAlignment = HorizontalAlignment.Stretch,
        };
        stack.Children.Add(FluentTheme.Title("服务器上还没有媒体库", 30));
        stack.Children.Add(FluentTheme.Body("选好每个媒体文件夹用什么方式识别影片，服务器就会开始扫描。", 15));

        var setupButton = FluentTheme.ApplyButton(new Button
        {
            Content = "设置媒体库",
            HorizontalAlignment = HorizontalAlignment.Left,
        }, FluentButtonStyle.Accent);
        AutomationProperties.SetAutomationId(setupButton, "SetupRequiredOpenSetup");
        setupButton.Click += (_, _) => ShellPage.Current?.NavigateToSetup();
        stack.Children.Add(setupButton);

        root.Children.Add(FluentTheme.CenteredCard(stack, maxWidth: 580, padding: new Thickness(28)));
        Content = root;
    }
}
