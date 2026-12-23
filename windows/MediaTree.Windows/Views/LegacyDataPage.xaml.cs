using MediaTree.Windows.Controls;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>Shown once after upgrading from a version that ran its own server on this computer.</summary>
public sealed partial class LegacyDataPage : Page
{
    public LegacyDataPage()
    {
        AutomationProperties.SetAutomationId(this, "LegacyDataPage");

        var stack = new StackPanel { Spacing = 16, HorizontalAlignment = HorizontalAlignment.Stretch };
        stack.Children.Add(FluentTheme.Title("这个版本不再自带服务器", 28));
        stack.Children.Add(LegacyDataGuide.Build(LegacyLocalData.Find()));

        var continueButton = FluentTheme.ApplyButton(new Button { Content = "知道了，继续" }, FluentButtonStyle.Accent);
        AutomationProperties.SetAutomationId(continueButton, "LegacyDataContinue");
        continueButton.Click += (_, _) =>
        {
            UiPreferenceStore.Update(state => state.LegacyDataNoticeSeen = true);
            AppServices.MainWindow?.OpenActiveServer();
        };
        stack.Children.Add(continueButton);

        var root = new Grid { Background = FluentTheme.Canvas, RequestedTheme = ElementTheme.Light };
        root.Children.Add(new ScrollViewer
        {
            Content = FluentTheme.CenteredCard(stack, maxWidth: 720, padding: new Thickness(28)),
            Padding = new Thickness(20),
        });
        Content = root;
    }
}
