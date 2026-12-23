using System;
using MediaTree.Windows.Models;
using MediaTree.Windows.Platform;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>Display choices that stay on this computer. Each one is saved as soon as it is changed.</summary>
internal sealed class PreferencesSection : SettingsSection
{
    public PreferencesSection()
        : base("界面", "SettingsUiPrefsCard")
    {
        var preferences = UiPreferenceStore.Load();
        AddOption("首页只显示封面，不显示标题和数量", "SettingsHideHomeTitleText", preferences.HideHomeTitleText, (state, isOn) => state.HideHomeTitleText = isOn);
        AddOption("首页显示文件夹原来的名称", "SettingsShowSourceName", preferences.ShowSourceName, (state, isOn) => state.ShowSourceName = isOn);
        AddStatusLine();
    }

    private void AddOption(string label, string automationId, bool isOn, Action<UiPreferenceState, bool> apply)
    {
        var box = FluentTheme.ApplyCheckBox(new CheckBox
        {
            Content = new TextBlock { Text = label, TextWrapping = TextWrapping.Wrap },
            IsChecked = isOn,
        });
        AutomationProperties.SetAutomationId(box, automationId);
        box.Click += (_, _) =>
        {
            try
            {
                UiPreferenceStore.Update(state => apply(state, box.IsChecked == true));
                ShowStatus("");
            }
            catch (Exception ex)
            {
                ShowStatus($"没有保存成功：{ex.Message}", isError: true);
            }
        };
        Body.Children.Add(box);
    }
}
