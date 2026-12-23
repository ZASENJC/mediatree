using System;
using System.Threading.Tasks;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>The server's TMDB token. The saved one is never shown, and is only replaced when a new one is typed.</summary>
internal sealed class TmdbSection : SettingsSection
{
    private readonly PasswordBox _tokenBox = PasswordInput("新的 TMDB 读访问令牌", "SettingsTmdbAccessToken", "以 eyJ 开头的 Read Access Token");
    private readonly Button _clearButton;

    public TmdbSection()
        : base("TMDB", "SettingsTmdbCard")
    {
        Body.Children.Add(FluentTheme.Body("用 TMDB 识别电影和剧集时需要。令牌保存在服务器上，可以在 themoviedb.org 免费申请。", 13));
        Body.Children.Add(_tokenBox);
        var actions = Row();
        AddButton(actions, "保存令牌", "SettingsSaveTmdb", SaveAsync, FluentButtonStyle.Accent);
        _clearButton = AddButton(actions, "删除令牌", "SettingsClearTmdb", ClearAsync);
        Body.Children.Add(actions);
        AddStatusLine();
    }

    public override async Task LoadAsync()
    {
        try
        {
            var isConfigured = (await AppServices.Media.Api.GetConfigAsync()).TmdbConfigured;
            _clearButton.Visibility = isConfigured ? Visibility.Visible : Visibility.Collapsed;
            ShowStatus(isConfigured ? "服务器已经设置了令牌。" : "服务器还没有设置令牌。");
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to load the TMDB setting.");
            ShowStatus($"没有读到 TMDB 设置：{ex.Message}", isError: true);
        }
    }

    private async Task SaveAsync()
    {
        var token = _tokenBox.Password.Trim();
        if (token.Length == 0)
        {
            ShowStatus("请先填写令牌。", isError: true);
            return;
        }

        await AppServices.Media.Api.SaveTmdbConfigAsync(token);
        _tokenBox.Password = "";
        await LoadAsync();
    }

    private async Task ClearAsync()
    {
        if (await ConfirmAsync("删除 TMDB 令牌", "删除后，服务器不能再从 TMDB 获取影片资料。已有的资料不受影响。", "删除"))
        {
            await AppServices.Media.Api.SaveTmdbConfigAsync("");
            await LoadAsync();
        }
    }
}
