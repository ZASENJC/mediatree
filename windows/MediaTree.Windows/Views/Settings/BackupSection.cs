using System;
using System.Collections.Generic;
using System.IO;
using System.Threading.Tasks;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Windows.Storage.Pickers;

namespace MediaTree.Windows.Views;

/// <summary>Saves the server's data to this computer, and puts a backup back.</summary>
internal sealed class BackupSection : SettingsSection
{
    public BackupSection()
        : base("备份与恢复", "SettingsBackupCard")
    {
        Body.Children.Add(FluentTheme.Body("把服务器的数据备份到这台电脑。完整备份还包含封面图片，文件会大很多。备份不包含影片。", 13));
        AddButton(Body, "下载数据库备份", "SettingsBackupCore", () => SaveAsync("core", ".db", "MediaTree 数据库备份"), FluentButtonStyle.Accent);
        AddButton(Body, "下载完整备份", "SettingsBackupFull", () => SaveAsync("full", ".gz", "MediaTree 完整备份"));
        AddButton(Body, "从备份恢复", "SettingsRestoreBackup", RestoreAsync);
        AddStatusLine();
    }

    private async Task SaveAsync(string type, string extension, string description)
    {
        var picker = new FileSavePicker
        {
            SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
            SuggestedFileName = $"mediatree_{type}_{DateTime.Now:yyyyMMdd}{(type == "full" ? ".tar" : "")}",
        };
        picker.FileTypeChoices.Add(description, new List<string> { extension });
        AttachPicker(picker);
        if (await picker.PickSaveFileAsync() is not { } file)
        {
            return;
        }

        ShowStatus("正在下载备份，请不要关闭程序…");
        try
        {
            await AppServices.Media.Api.DownloadBackupAsync(type, file.Path);
        }
        catch
        {
            // The picker creates an empty file up front; it must not look like a backup.
            if (File.Exists(file.Path) && new FileInfo(file.Path).Length == 0)
            {
                File.Delete(file.Path);
            }

            throw;
        }

        ShowStatus($"备份已保存到 {file.Path}");
    }

    private async Task RestoreAsync()
    {
        var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.DocumentsLibrary };
        picker.FileTypeFilter.Add(".db");
        picker.FileTypeFilter.Add(".gz");
        AttachPicker(picker);
        if (await picker.PickSingleFileAsync() is not { } file
            || !await ConfirmAsync("从备份恢复", $"服务器现在的媒体库、观看进度和收藏会换成备份“{file.Name}”里的内容，不能撤销。建议先下载一份当前的备份。", "恢复"))
        {
            return;
        }

        ShowStatus("正在恢复…");
        var result = await AppServices.Media.Api.RestoreBackupAsync(file.Path);
        AppServices.Media.Library.NotifyLibrariesChanged();
        ShowStatus(result.OrphanCount is > 0
            ? $"恢复完成。有 {result.OrphanCount} 条观看记录找不到对应的影片，记录已经保留。"
            : "恢复完成。");
    }
}
