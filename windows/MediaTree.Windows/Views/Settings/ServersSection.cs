using System;
using System.Linq;
using System.Threading.Tasks;
using MediaTree.Windows.Controls;
using MediaTree.Windows.Platform;
using MediaTree.Windows.Providers;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>The saved servers: add, edit, delete, switch.</summary>
internal sealed class ServersSection : SettingsSection
{
    private readonly StackPanel _list = new() { Spacing = 10 };

    public ServersSection()
        : base("服务器", "SettingsServersCard")
    {
        Body.Children.Add(FluentTheme.Body("可以保存多台服务器，随时切换。账号密码由 Windows 加密保存，只有当前 Windows 用户能读取。", 13));
        Body.Children.Add(_list);
        var actions = Row();
        AddButton(actions, "添加服务器", "SettingsAddServer", () => EditAsync(null), FluentButtonStyle.Accent);
        Body.Children.Add(actions);
        AddStatusLine();

        if (LegacyLocalData.Find().Count > 0)
        {
            var legacyActions = Row();
            AddButton(legacyActions, "查看旧版本机数据", "SettingsLegacyData", ShowLegacyDataAsync);
            Body.Children.Add(legacyActions);
        }

        ShowServers();
    }

    private void ShowServers()
    {
        _list.Children.Clear();
        foreach (var group in MediaSourceListPresenter.BuildGroups(MediaSourceProfileStore.Load()))
        {
            foreach (var server in group.Sources)
            {
                _list.Children.Add(CreateTile(server));
            }
        }
    }

    private Border CreateTile(MediaSourceListItem server)
    {
        var isInUse = server.Id == AppServices.Session.Source?.Id;
        var stack = new StackPanel { Spacing = 8 };
        stack.Children.Add(Heading(isInUse ? $"{server.DisplayName}（正在使用）" : server.DisplayName));
        stack.Children.Add(FluentTheme.Body($"{server.Kind.DisplayName()} · {server.Endpoint}", 12));

        var actions = Row();
        var id = IdPart(server.Id);
        if (!isInUse)
        {
            AddButton(actions, "切换", $"SettingsSwitchServer_{id}", () => SwitchAsync(server.Id), FluentButtonStyle.Accent);
        }

        AddButton(actions, "修改", $"SettingsEditServer_{id}", () => EditAsync(Find(server.Id)));
        AddButton(actions, "删除", $"SettingsDeleteServer_{id}", () => DeleteAsync(Find(server.Id)));
        stack.Children.Add(actions);
        return Tile(stack, $"SettingsServer_{id}");
    }

    private async Task SwitchAsync(string id)
    {
        var server = Find(id);
        ShowStatus($"正在连接“{server.DisplayName}”…");
        await UseAsync(server);
    }

    /// <summary>Connects first; if that fails, the current server stays in use and the reason is shown here.</summary>
    private static async Task UseAsync(MediaSourceProfileRecord server)
    {
        await AppServices.Session.ConnectAsync(server);
        MediaSourceProfileStore.SetActive(server.Id);
        ShellPage.Current?.ReloadActiveMediaSource();
    }

    private async Task EditAsync(MediaSourceProfileRecord? editing)
    {
        using var form = new ServerConnectionForm(editing);
        MediaSourceProfileRecord? saved = null;
        var dialog = new WindowModalDialog(editing is null ? "添加服务器" : "修改服务器", form.View, "保存")
        {
            MaxWidth = 560,
            ContentMaxWidth = 510,
        };
        dialog.PrimaryActionAsync = async () => (saved = await form.SaveAsync()) is not null;
        form.SavedWithNewAdmin += (_, record) =>
        {
            saved = record;
            dialog.Hide();
        };
        await dialog.ShowAsync();
        if (saved is null)
        {
            return;
        }

        if (saved.Id == AppServices.Session.Source?.Id)
        {
            ShowStatus("已保存，正在重新连接…");
            await UseAsync(saved);
            return;
        }

        ShowServers();
        ShowStatus($"已保存“{saved.DisplayName}”。点“切换”就能使用它。");
    }

    private async Task DeleteAsync(MediaSourceProfileRecord server)
    {
        if (!await ConfirmAsync("删除服务器", $"从这个程序里删除“{server.DisplayName}”和它保存的账号。服务器上的影片和资料不受影响。", "删除"))
        {
            return;
        }

        var wasInUse = server.Id == AppServices.Session.Source?.Id;
        MediaSourceProfileStore.Remove(server.Id);
        MediaSourceCredentialStore.Clear(server.Id);
        if (wasInUse)
        {
            AppServices.Session.Close();
            AppServices.MainWindow?.OpenActiveServer();
            return;
        }

        ShowServers();
        ShowStatus($"已删除“{server.DisplayName}”。");
    }

    private static async Task ShowLegacyDataAsync()
        => await new WindowModalDialog("旧版本机数据", LegacyDataGuide.Build(LegacyLocalData.Find()), "知道了", "关闭").ShowAsync();

    private static MediaSourceProfileRecord Find(string id)
        => MediaSourceProfileStore.Load().Sources.FirstOrDefault(source => source.Id == id)
            ?? throw new InvalidOperationException("这台服务器已经不在列表里了。");
}
