using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Controls;

/// <summary>Explains where the data of the old built-in server is and how to move it. It never touches that data.</summary>
internal static class LegacyDataGuide
{
    public static FrameworkElement Build(IReadOnlyList<LegacyDataFolder> folders)
    {
        var stack = new StackPanel { Spacing = 12 };
        stack.Children.Add(FluentTheme.Body(
            "以前的版本会在这台电脑上运行一个服务器。现在程序只负责连接服务器，媒体库、扫描和资料都由服务器处理。", 14));
        stack.Children.Add(FluentTheme.Body("你原来的数据没有动过，还在这里：", 14));
        foreach (var folder in folders)
        {
            stack.Children.Add(FolderRow(folder));
        }

        stack.Children.Add(Heading("怎样搬到服务器"));
        var steps = new List<string>
        {
            "准备一台 MediaTree 服务器。NAS 或另一台电脑都可以，也可以就在这台电脑上用 Docker Desktop 运行。安装方法见项目主页。",
            "先停止服务器，再把上面文件夹里的全部内容复制到服务器的 data 目录，然后启动服务器。请复制，不要剪切，原来的数据留作备份。",
            "把存放影片的文件夹挂载到服务器的 /media 下面。" + MediaFolders(folders),
            "在下一步填写服务器地址，用原来的账号登录。旧版自动保存的账号可以一键填入。",
        };
        for (var i = 0; i < steps.Count; i++)
        {
            stack.Children.Add(FluentTheme.Body($"{i + 1}. {steps[i]}", 14));
        }

        stack.Children.Add(Heading("需要知道的事"));
        stack.Children.Add(FluentTheme.Body(
            "登录账号和 TMDB 设置会一起过去。服务器上的影片路径和 Windows 不一样，所以影片要重新扫描，原来的观看进度和收藏不会自动对上。", 14));
        stack.Children.Add(FluentTheme.Body(
            "如果是用安装包安装的，卸载程序时 Windows 可能会一起删除上面的文件夹。请先复制出来，再卸载。", 14));
        return stack;
    }

    private static string MediaFolders(IReadOnlyList<LegacyDataFolder> folders)
    {
        var paths = folders.SelectMany(folder => folder.MediaFolders).Distinct(StringComparer.OrdinalIgnoreCase).ToList();
        return paths.Count == 0 ? "" : $"你原来添加过：{string.Join("、", paths)}。";
    }

    private static Grid FolderRow(LegacyDataFolder folder)
    {
        var row = new Grid { ColumnSpacing = 12 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var text = new StackPanel { Spacing = 2, VerticalAlignment = VerticalAlignment.Center };
        text.Children.Add(new TextBlock
        {
            Text = folder.Path,
            IsTextSelectionEnabled = true,
            TextWrapping = TextWrapping.Wrap,
            Foreground = FluentTheme.TextPrimary,
        });
        text.Children.Add(FluentTheme.Body($"最后使用：{folder.LastUsedUtc.ToLocalTime():yyyy-MM-dd}", 12));
        row.Children.Add(text);

        var openButton = FluentTheme.ApplyButton(new Button { Content = "打开文件夹" });
        AutomationProperties.SetAutomationId(openButton, "LegacyDataOpenFolder");
        openButton.Click += (_, _) => OpenFolder(folder.Path);
        Grid.SetColumn(openButton, 1);
        row.Children.Add(openButton);
        return row;
    }

    private static TextBlock Heading(string text)
    {
        var heading = FluentTheme.Title(text, 18);
        heading.Margin = new Thickness(0, 8, 0, 0);
        return heading;
    }

    private static void OpenFolder(string path)
    {
        try
        {
            Process.Start(new ProcessStartInfo { FileName = path, UseShellExecute = true });
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to open the old data folder.");
        }
    }
}
