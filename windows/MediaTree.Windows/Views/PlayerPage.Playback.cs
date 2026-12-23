using System;
using System.Linq;
using System.Threading.Tasks;
using MediaTree.Windows.Services;
using MediaTree.Windows.Styles;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace MediaTree.Windows.Views;

/// <summary>Opening a video, noticing that it stopped, trying again, and saving the position.</summary>
public sealed partial class PlayerPage
{
    private const double MinimumResumeSeconds = 5;
    private static readonly TimeSpan LeaveSaveLimit = TimeSpan.FromSeconds(2);

    private readonly PlaybackMonitor _monitor = new();
    private readonly StackPanel _noticePanel;
    private readonly TextBlock _statusText;
    private readonly Button _noticeButton;
    private readonly string _sourceId = AppServices.Session.Source?.Id ?? "";
    private Action? _noticeAction;
    private IMpvPlayerService? _player;
    private double _savedPosition;
    private int _openAttempt;
    private bool _playbackOver;
    private bool _hasProblem;
    private bool _savedOnLeave;
    private bool _closed;

    /// <summary>
    /// Opens the video again where it stopped. The shell also calls this after signing in and once the server is
    /// back; a video that is still playing is left alone.
    /// </summary>
    public void RetryAfterProblem()
    {
        if (_hasProblem)
        {
            _ = OpenPlaybackAsync(_monitor.LastPosition, offerResume: _monitor.LastPosition <= 0);
        }
    }

    private static (StackPanel Panel, TextBlock Text, Button Button) BuildNotice()
    {
        var text = new TextBlock
        {
            Foreground = Brush(0xFF, 0xFF, 0xFF),
            TextAlignment = TextAlignment.Center,
            TextWrapping = TextWrapping.WrapWholeWords,
        };
        AutomationProperties.SetAutomationId(text, "PlayerStatusText");
        AutomationProperties.SetLiveSetting(text, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Polite);

        var button = FluentTheme.ApplyButton(new Button
        {
            MinWidth = 112,
            HorizontalAlignment = HorizontalAlignment.Center,
        }, FluentButtonStyle.Accent);
        AutomationProperties.SetAutomationId(button, "PlayerRetry");

        var panel = new StackPanel
        {
            Spacing = 14,
            MaxWidth = 600,
            Margin = new Thickness(24),
            Visibility = Visibility.Collapsed,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
        };
        panel.Children.Add(text);
        panel.Children.Add(button);
        return (panel, text, button);
    }

    private async Task OpenPlaybackAsync(double startPosition, bool offerResume)
    {
        var attempt = ++_openAttempt;
        var isRetry = attempt > 1;
        _hasProblem = false;
        ShowNotice("正在打开视频…");

        try
        {
            if (_movie is null)
            {
                await LoadMovieAsync();
                if (!IsCurrent(attempt))
                {
                    return;
                }
            }

            var api = AppServices.Media.Api;
            if (isRetry)
            {
                api.ForgetMediaToken();
            }

            var source = await api.BuildPlaybackSourceAsync(_movieId);
            if (!IsCurrent(attempt))
            {
                return;
            }

            // The position could not be sent while the server was away.
            _ = TrySaveProgressAsync(stopped: false);
            var player = EnsurePlayer();
            _monitor.Begin(startPosition);
            _playbackOver = false;
            await player.LoadAsync(source, PlaybackWindowTitle(), startPosition);
            await SetVolumeAsync(_volumeSlider.Value, showOsd: false);
            SetPlaybackControlsEnabled(true);

            if (offerResume && _savedPosition > MinimumResumeSeconds)
            {
                ShowResumePrompt(_savedPosition);
            }

            _ = AddExternalSubtitlesAsync(attempt, SelectedExternalSubtitle());
            _saveTimer.Start();
            ScheduleChromeHide();
        }
        catch (MediaServerException ex) when (ex.Kind == ServerErrorKind.Unauthorized)
        {
            ShowProblem(attempt, new PlaybackProblem("登录已经失效，重新登录后可以继续播放。", NeedsSignIn: true));
        }
        catch (MediaServerException ex)
        {
            ShowProblem(attempt, new PlaybackProblem(ex.Message, NeedsSignIn: false));
        }
        catch (DllNotFoundException ex)
        {
            ShellLogger.Error(ex, "libmpv or something it needs is missing.");
            ShowProblem(attempt, new PlaybackProblem("播放器组件加载不了，常见原因是显卡驱动太旧或没有装。请更新显卡驱动后再试。", NeedsSignIn: false));
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to start native playback.");
            ShowProblem(attempt, new PlaybackProblem("播放器没能启动。请重试；还是不行的话，请重新安装这个程序。", NeedsSignIn: false));
        }
    }

    private async Task LoadMovieAsync()
    {
        var movie = await AppServices.Media.Movie.GetMovieDetailAsync(_movieId);
        var progress = await AppServices.Media.Movie.GetProgressAsync(_movieId);
        if (_closed)
        {
            return;
        }

        _movie = movie;
        _savedPosition = progress.Position;
        _titleText.Text = movie.BestTitle;
        UpdatePlaybackWindowTitle(paused: true);
        UpdateDetail(movie, progress);
        _ = LoadEpisodesAsync(movie);
        _ = LoadSpecialsAsync(movie);
        _ = LoadThumbnailsAsync(movie);
    }

    private IMpvPlayerService EnsurePlayer()
    {
        if (_player is null)
        {
            _player = new LibMpvPlayerService();
            _player.StateChanged += OnPlayerStateChanged;
            _player.PlaybackEnded += OnPlaybackEnded;
            _playerHost.AttachService(_player);
        }

        return _player;
    }

    private async Task AddExternalSubtitlesAsync(int attempt, int selected)
    {
        try
        {
            var subtitles = await PlaybackSupport.GetExternalSubtitlesAsync(AppServices.Media.Api, _movieId, selected);
            if (IsCurrent(attempt) && subtitles.Count > 0)
            {
                _player?.AddExternalSubtitles(subtitles);
            }
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to load the subtitle files of this video.");
            if (IsCurrent(attempt))
            {
                ShowOsd("外挂字幕没有加载成功");
            }
        }
    }

    /// <summary>Keeps the user's choice across a retry. The first file is shown when nothing was chosen yet.</summary>
    private int SelectedExternalSubtitle()
    {
        var external = SubtitleTracks(_state).Where(track => track.External).ToList();
        return external.Count == 0 ? 0 : external.FindIndex(track => track.Id == _state.SubtitleId);
    }

    private void OnPlaybackEnded(object? sender, PlaybackEndReason reason)
        => DispatcherQueue.TryEnqueue(() =>
        {
            if (!_closed)
            {
                _ = HandlePlaybackEndAsync(_monitor.End(reason));
            }
        });

    private async Task HandlePlaybackEndAsync(PlaybackEnd end)
    {
        if (end == PlaybackEnd.Ignored)
        {
            return;
        }

        _playbackOver = true;
        _saveTimer.Stop();
        SetPlaybackControlsEnabled(false);
        if (end == PlaybackEnd.Finished)
        {
            ShowNotice("播放结束。", "重新播放", () => _ = OpenPlaybackAsync(0, offerResume: false));
            await TrySaveProgressAsync(stopped: true);
            return;
        }

        var attempt = _openAttempt;
        _ = TrySaveProgressAsync(stopped: false);
        ShowNotice("播放停住了，正在检查服务器…");
        PlaybackProblem problem;
        try
        {
            problem = await PlaybackSupport.DescribeProblemAsync(AppServices.Media.Api, _movieId, end);
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to find out why playback stopped.");
            problem = new PlaybackProblem("播放中断了，也没能查出原因。请重试。", NeedsSignIn: false);
        }

        ShowProblem(attempt, problem);
    }

    private void ShowProblem(int attempt, PlaybackProblem problem)
    {
        if (!IsCurrent(attempt))
        {
            return;
        }

        _hasProblem = true;
        SetPlaybackControlsEnabled(false);
        if (problem.NeedsSignIn)
        {
            if (_fullScreenMode)
            {
                ToggleFullScreenMode();
            }

            ShowNotice(problem.Message, "重新登录", () => AppServices.MainWindow?.ShowSignIn());
            AppServices.MainWindow?.ShowSignIn();
            return;
        }

        ShowNotice(problem.Message, "重试", RetryAfterProblem);
    }

    private void ShowNotice(string message, string actionLabel = "", Action? action = null)
    {
        _statusText.Text = message;
        _noticeAction = action;
        _noticeButton.Content = actionLabel;
        _noticeButton.Visibility = action is null ? Visibility.Collapsed : Visibility.Visible;
        _noticePanel.Visibility = Visibility.Visible;
        ShowChrome(true);
    }

    private void HideNotice()
    {
        _noticeAction = null;
        _noticePanel.Visibility = Visibility.Collapsed;
    }

    private void SetPlaybackControlsEnabled(bool enabled)
    {
        _playPauseButton.IsEnabled = enabled;
        _progressSlider.IsEnabled = enabled;
        _volumeSlider.IsEnabled = enabled;
        _speedBox.IsEnabled = enabled;
        if (!enabled)
        {
            // These two come back by themselves once the player reports its tracks.
            _subtitleButton.IsEnabled = false;
            _audioButton.IsEnabled = false;
        }
    }

    private bool IsCurrent(int attempt) => !_closed && attempt == _openAttempt;

    private async void OnSaveTimerTick(object? sender, object args)
        => await TrySaveProgressAsync(stopped: false);

    /// <summary>Saves before another page asks for the progress, but never keeps the user waiting for a dead server.</summary>
    private async Task SaveBeforeLeavingAsync()
    {
        _savedOnLeave = true;
        await Task.WhenAny(TrySaveProgressAsync(stopped: true), Task.Delay(LeaveSaveLimit));
    }

    private async Task TrySaveProgressAsync(bool stopped)
    {
        // While the resume question is open the position on the server is still the better one.
        if (_movieId <= 0 || _resumePosition > 0 || !_monitor.CanSave)
        {
            return;
        }

        // The user may have switched servers meanwhile, and this id means another video there.
        if (AppServices.Session.Source?.Id != _sourceId)
        {
            return;
        }

        try
        {
            await AppServices.Media.PlaybackProgress.SaveAsync(_movieId, _monitor.LastPosition, _monitor.Duration, stopped);
        }
        catch (Exception ex)
        {
            ShellLogger.Error(ex, "Failed to save native playback progress.");
        }
    }

    private async void OnUnloaded(object sender, RoutedEventArgs args)
    {
        _closed = true;
        _chromeTimer.Stop();
        _playbackShortcutClickGuardTimer.Stop();
        _resumePromptTimer.Stop();
        _saveTimer.Stop();
        RestoreWindowChrome();
        ClosePlayer();
        if (!_savedOnLeave)
        {
            await TrySaveProgressAsync(stopped: true);
        }
    }

    private void ClosePlayer()
    {
        if (_player is not { } player)
        {
            return;
        }

        _player = null;
        player.StateChanged -= OnPlayerStateChanged;
        player.PlaybackEnded -= OnPlaybackEnded;
        _playerHost.DetachService();
        _ = Task.Run(() =>
        {
            try
            {
                player.Dispose();
            }
            catch (Exception ex)
            {
                ShellLogger.Error(ex, "Failed to close the native player.");
            }
        });
    }
}
