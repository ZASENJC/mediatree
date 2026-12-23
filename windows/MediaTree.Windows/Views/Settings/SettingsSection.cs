using System;
using System.Threading.Tasks;
using MediaTree.Windows.Platform;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using WinRT.Interop;

namespace MediaTree.Windows.Views;

/// <summary>One card on the settings page. It loads and reports on its own, so one failure does not blank the others.</summary>
internal abstract class SettingsSection
{
    private readonly TextBlock _status;

    protected SettingsSection(string title, string automationId)
    {
        Body.Children.Add(FluentTheme.Title(title, 20));
        _status = new TextBlock { TextWrapping = TextWrapping.Wrap, Visibility = Visibility.Collapsed, IsTextSelectionEnabled = true };
        AutomationProperties.SetAutomationId(_status, $"{automationId}Status");
        AutomationProperties.SetLiveSetting(_status, AutomationLiveSetting.Polite);
        Card = FluentTheme.Card(Body, new Thickness(22));
        AutomationProperties.SetAutomationId(Card, automationId);
    }

    public Border Card { get; }

    protected StackPanel Body { get; } = new() { Spacing = 12, HorizontalAlignment = HorizontalAlignment.Stretch };

    public virtual Task LoadAsync() => Task.CompletedTask;

    /// <summary>Called when the page is left: stop timers here.</summary>
    public virtual void Stop()
    {
    }

    /// <summary>Puts the status line at the current end of the card.</summary>
    protected void AddStatusLine() => Body.Children.Add(_status);

    protected void ShowStatus(string message, bool isError = false)
    {
        _status.Text = message;
        _status.Foreground = isError ? FluentTheme.Error : FluentTheme.TextSecondary;
        _status.Visibility = message.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    protected Button AddButton(Panel parent, string label, string automationId, Func<Task> action, FluentButtonStyle style = FluentButtonStyle.Standard)
    {
        var button = FluentTheme.ApplyButton(new Button { Content = label }, style);
        AutomationProperties.SetAutomationId(button, automationId);
        button.Click += async (_, _) => await RunAsync(button, label, action);
        parent.Children.Add(button);
        return button;
    }

    /// <summary>Runs a button's action once at a time and turns every failure into a message on the card.</summary>
    private async Task RunAsync(Button button, string label, Func<Task> action)
    {
        button.IsEnabled = false;
        try
        {
            await action();
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, $"Settings action failed: {button.GetValue(AutomationProperties.AutomationIdProperty)}.");
            ShowStatus($"{label}没有成功：{ex.Message}", isError: true);
        }
        finally
        {
            button.IsEnabled = true;
        }
    }

    protected static StackPanel Row() => new() { Orientation = Orientation.Horizontal, Spacing = 8 };

    protected static TextBox TextInput(string header, string automationId)
    {
        var box = FluentTheme.ApplyTextInput(new TextBox { Header = header, HorizontalAlignment = HorizontalAlignment.Stretch });
        AutomationProperties.SetAutomationId(box, automationId);
        return box;
    }

    protected static PasswordBox PasswordInput(string header, string automationId, string placeholder = "")
    {
        var box = FluentTheme.ApplyPasswordInput(new PasswordBox
        {
            Header = header,
            PlaceholderText = placeholder,
            HorizontalAlignment = HorizontalAlignment.Stretch,
        });
        AutomationProperties.SetAutomationId(box, automationId);
        return box;
    }

    protected static Border Tile(UIElement child, string automationId)
    {
        var tile = new Border
        {
            Padding = new Thickness(14),
            CornerRadius = FluentTheme.CardCornerRadius,
            Background = FluentTheme.LayerAlt,
            BorderBrush = FluentTheme.Border,
            BorderThickness = new Thickness(1),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            Child = child,
        };
        AutomationProperties.SetAutomationId(tile, automationId);
        return tile;
    }

    protected static TextBlock Heading(string text) => FluentTheme.Title(text, 15);

    /// <summary>Automation ids may not depend on characters such as slashes.</summary>
    protected static string IdPart(string value) => string.Concat(value.Split('/', '\\', ':', '.', ' '));

    protected static void AttachPicker(object picker)
    {
        if (AppServices.MainWindow is { } window)
        {
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(window));
        }
    }

    protected static async Task<bool> ConfirmAsync(string title, string message, string confirmLabel)
    {
        var confirmed = false;
        var dialog = new WindowModalDialog(title, FluentTheme.Body(message, 14), confirmLabel)
        {
            MaxWidth = 520,
            ContentMaxWidth = 470,
            PrimaryActionAsync = () =>
            {
                confirmed = true;
                return Task.FromResult(true);
            },
        };
        await dialog.ShowAsync();
        return confirmed;
    }
}
