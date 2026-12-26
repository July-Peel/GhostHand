using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Threading;
using Windows.Media;
using Microsoft.Win32;
using Windows.Media.Core;
using Windows.Media.Playback;

namespace GhostHand.Helper;

internal sealed class MusicPlayer : IDisposable
{
    private sealed class Channel(string name)
    {
        public readonly string Name = name;
        public MediaPlayer? Player;
        public MediaPlaybackList? Playlist;
        public readonly Dictionary<int, JsonElement> SpeechItems = new();
        public int Revision;
        public bool AwaitingChunk, VolumeOverride, ModeOverride;
        public string Session = "", Title = "", Artist = "", Subtitle = "", Badge = "", Voice = "", Mode = "", State = "idle";
        public string Policy = "keep";
        public int Index, Count, Volume;
        public long Duration;
        public bool UserPaused;
        public DateTime Started;
        public Cue[] Cues = [];
    }
    private sealed record Cue(long Start, long End, string Text);
    private readonly Channel music = new("music");
    private readonly Channel speech = new("tts");
    private readonly Dispatcher dispatcher = Application.Current.Dispatcher;
    private MusicMarquee? overlay;
    private readonly TaskMarquee taskMarquee;
    private bool desktopAvailable = DesktopCapture.IsDefaultDesktop();
    private bool capturing;
    private readonly DispatcherTimer timer;
    private readonly Func<object, Task> emit;
    private double duckGain = 1;
    private DateTime gainAt = DateTime.UtcNow;
    private bool closed;

    public MusicPlayer(TaskMarquee taskMarquee, Func<object, Task> emit)
    {
        this.taskMarquee = taskMarquee;
        this.emit = emit;
        SystemEvents.SessionSwitch += OnSessionSwitch;
        timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(125) };
        timer.Tick += (_, _) => Render();
    }

    public bool HasPlayback => music.Player != null || speech.Player != null;

    private Channel Selected => speech.Player != null ? speech : music;
    public async Task PrepareCaptureAsync(CancellationToken token)
    {
        capturing = true;
        overlay?.Hide();
        await dispatcher.InvokeAsync(() => { }, DispatcherPriority.ContextIdle, token);
        await Task.Delay(40, token);
    }
    public void FinishCapture() { capturing = false; Render(); }

    private void OnSessionSwitch(object sender, SessionSwitchEventArgs args)
    {
        _ = dispatcher.InvokeAsync(() =>
        {
            if (closed) return;
            switch (args.Reason)
            {
                case SessionSwitchReason.SessionLock:
                case SessionSwitchReason.ConsoleDisconnect:
                case SessionSwitchReason.RemoteDisconnect:
                    desktopAvailable = false;
                    break;
                case SessionSwitchReason.SessionUnlock:
                case SessionSwitchReason.ConsoleConnect:
                case SessionSwitchReason.RemoteConnect:
                    desktopAvailable = DesktopCapture.IsDefaultDesktop();
                    break;
            }
            Render();
        });
    }

    public object Execute(string method, JsonElement args)
    {
        switch (method)
        {
            case "audio.folder":
                var folder = Environment.GetFolderPath(Environment.SpecialFolder.MyMusic);
                if (string.IsNullOrEmpty(folder)) folder = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), "Music");
                return Path.Combine(folder, "GhostHand");
            case "audio.clipboard":
                var text = Clipboard.ContainsText() ? Clipboard.GetText() : "";
                if (text.Length > 40_000)
                    throw new CaptureException("E_TTS_FILE_UNREADABLE: 剪贴板文本过长，请使用文件路径");
                return text;
            case "audio.scan": return new { ok = true };
        }
        var channel = Text(args, "channel") == "tts" ? speech : music;
        if (method == "audio.play")
            Play(channel, args);
        else if (method is "audio.enqueue" or "audio.dequeue")
            EditQueue(channel, args, append: method == "audio.enqueue");
        else if (method == "audio.control" && Text(args, "channel") == "all")
        {
            var action = Text(args, "action");
            var (first, second) = action == "pause" ? (music, speech) : (speech, music);
            Act(first, action, args, "mcp_call");
            Act(second, action, args, "mcp_call");
            return new { music = Snapshot(music), tts = Snapshot(speech) };
        }
        else if (method == "audio.control")
        {
            var expected = Text(args, "session_id");
            if (expected.Length > 0 && (channel.Session != expected || channel.Revision != Number(args, "revision")))
                throw new CaptureException("E_AUDIO_QUEUE_STALE");
            Act(channel, Text(args, "action"), args, "mcp_call");
        }
        else if (method == "audio.overlay")
        {
            channel.Mode = Text(args, "marquee_mode", "flash_then_banner");
            channel.ModeOverride = true;
            Render();
        }
        else throw new CaptureException("E_CAP_UNSUPPORTED");
        return Snapshot(channel);
    }

    private void Play(Channel c, JsonElement args)
    {
        var url = StreamUri(args);
        desktopAvailable = DesktopCapture.IsDefaultDesktop();
        var player = new MediaPlayer { AutoPlay = false };
        var continuing = c.Session == Text(args, "session_id");
        DisposePlayer(c);
        c.Player = player;
        if (!timer.IsEnabled) timer.Start();
        c.Session = Text(args, "session_id");
        c.Revision = (int)Number(args, "revision");
        c.AwaitingChunk = false;
        if (!continuing)
        {
            c.VolumeOverride = c.ModeOverride = false;
            c.UserPaused = false;
        }
        SetChunk(c, args);
        c.State = "buffering";
        if (!continuing) c.Started = DateTime.UtcNow;
        try
        {
            player.CommandManager.IsEnabled = false;
            var transport = player.SystemMediaTransportControls;
            transport.IsEnabled = true;
            transport.IsPlayEnabled = transport.IsPauseEnabled = transport.IsStopEnabled = true;
            transport.DisplayUpdater.Type = MediaPlaybackType.Music;
            transport.DisplayUpdater.MusicProperties.Title = c.Title;
            transport.DisplayUpdater.MusicProperties.Artist = c.Artist.Length == 0 ? c.Subtitle : c.Artist;
            transport.DisplayUpdater.Update();
            transport.ButtonPressed += (_, e) => Post(c, player, () =>
            {
                if (c != Selected) return;
                var action = e.Button switch
                {
                    SystemMediaTransportControlsButton.Play => "resume",
                    SystemMediaTransportControlsButton.Pause => "pause",
                    SystemMediaTransportControlsButton.Stop => "stop",
                    _ => ""
                };
                if (action.Length != 0) Act(c, action, default, "user_clicked");
            });
            player.MediaOpened += (_, _) => Post(c, player, () =>
            {
                if (c.Playlist == null)
                    c.Duration = Math.Max(c.Duration, (long)player.PlaybackSession.NaturalDuration.TotalMilliseconds);
                var playing = player.PlaybackSession.PlaybackState == MediaPlaybackState.Playing;
                Publish(c, Blocked(c) ? "paused" : playing ? "playing" : "buffering", "mcp_call");
            });
            player.PlaybackSession.PlaybackStateChanged += (_, _) => Post(c, player, () =>
            {
                if (c.State is "idle" or "ended" or "error" or "stopped") return;
                var state = player.PlaybackSession.PlaybackState switch
                {
                    MediaPlaybackState.Playing => "playing",
                    MediaPlaybackState.Buffering or MediaPlaybackState.Opening => "buffering",
                    MediaPlaybackState.Paused => "paused",
                    _ => c.State,
                };
                if (state != c.State) Publish(c, state, c.UserPaused ? "user_clicked" : "mcp_call");
            });
            player.MediaEnded += (_, _) => Post(c, player, () =>
            {
                if (c.Playlist?.CurrentItem is MediaPlaybackItem active && ItemIndex(active) != c.Index)
                    return;
                Publish(c, "ended", "track_ended");
                if (c == speech && c.Index + 1 < c.Count)
                {
                    c.AwaitingChunk = true;
                    c.State = "buffering";
                    Render();
                }
                else Finish(c);
            });
            player.MediaFailed += (_, _) => Post(c, player, () =>
            {
                Publish(c, "error", "decode_error", "E_PLAYBACK_DECODE_FAILED");
                Finish(c);
            });
            player.Volume = c.Volume / 100.0;
            if (c == speech && c.Revision > 0) StartList(c, player, args, url);
            else player.Source = MediaSource.CreateFromUri(url);
            ApplyFocus();
            if (!Blocked(c)) player.Play();
            Publish(c, Blocked(c) ? "paused" : "buffering", "mcp_call");
        }
        catch
        {
            Finish(c);
            throw new CaptureException("E_PLAYBACK_DECODE_FAILED");
        }
    }

    private void StartList(Channel c, MediaPlayer player, JsonElement args, Uri url)
    {
        var list = new MediaPlaybackList { MaxPlayedItemsToKeepOpen = 0 };
        c.Playlist = list;
        list.CurrentItemChanged += (_, change) =>
        {
            if (change.NewItem == null) return;
            var index = ItemIndex(change.NewItem);
            Post(c, player, () =>
            {
                if (index == c.Index || !c.SpeechItems.TryGetValue(index, out var item)) return;
                c.AwaitingChunk = false;
                SetChunk(c, item);
                while (list.Items.Count > 1 && ItemIndex(list.Items[0]) < index)
                {
                    var previous = ItemIndex(list.Items[0]);
                    list.Items.RemoveAt(0);
                    c.SpeechItems.Remove(previous);
                }
                var transport = player.SystemMediaTransportControls.DisplayUpdater;
                transport.MusicProperties.Artist = c.Subtitle;
                transport.Update();
                ApplyFocus();
                var state = c.UserPaused ? "paused" :
                    player.PlaybackSession.PlaybackState == MediaPlaybackState.Playing ? "playing" : "buffering";
                Publish(c, state, "chunk_started");
            });
        };
        list.ItemFailed += (_, _) => Post(c, player, () =>
        {
            Publish(c, "error", "decode_error", "E_PLAYBACK_DECODE_FAILED");
            Finish(c);
        });
        AddSpeechItem(c, args, url);
        player.Source = list;
    }

    private void EditQueue(Channel c, JsonElement args, bool append)
    {
        var index = (int)Number(args, "chunk_index");
        if (c.Playlist is not MediaPlaybackList list || c.Session != Text(args, "session_id") ||
            c.Revision != Number(args, "revision") || index != c.Index + 1 ||
            (list.CurrentItem is MediaPlaybackItem active && ItemIndex(active) >= index))
            throw new CaptureException("E_AUDIO_QUEUE_STALE");
        if (append)
        {
            if (!c.SpeechItems.ContainsKey(index)) AddSpeechItem(c, args, StreamUri(args));
            if (c.AwaitingChunk)
            {
                c.AwaitingChunk = false;
                for (var i = 0; i < list.Items.Count; i++)
                {
                    if (ItemIndex(list.Items[i]) != index) continue;
                    list.MoveTo((uint)i);
                    ApplyFocus();
                    break;
                }
            }
        }
        else
        {
            for (var i = list.Items.Count - 1; i >= 0; i--)
            {
                if (ItemIndex(list.Items[i]) != index) continue;
                list.Items.RemoveAt(i);
                c.SpeechItems.Remove(index);
                break;
            }
        }
    }

    private const string ChunkProperty = "GhostHandSpeechChunk";

    private static void AddSpeechItem(Channel c, JsonElement args, Uri url)
    {
        var index = (int)Number(args, "chunk_index");
        var source = MediaSource.CreateFromUri(url);
        source.CustomProperties[ChunkProperty] = index;
        c.SpeechItems.Add(index, args.Clone());
        try { c.Playlist!.Items.Add(new MediaPlaybackItem(source)); }
        catch { c.SpeechItems.Remove(index); throw; }
    }

    private static int ItemIndex(MediaPlaybackItem item) =>
        item.Source.CustomProperties.TryGetValue(ChunkProperty, out var value) && value is int index ? index : -1;

    private static Uri StreamUri(JsonElement args)
    {
        if (!Uri.TryCreate(Text(args, "stream_url"), UriKind.Absolute, out var url) ||
            url.Scheme != "http" || url.Host != "127.0.0.1" || !url.AbsolutePath.StartsWith("/stream/", StringComparison.Ordinal))
            throw new CaptureException("E_PLAYBACK_DECODE_FAILED");
        return url;
    }

    private static void SetChunk(Channel c, JsonElement args)
    {
        c.Title = Text(args, "title");
        c.Artist = Text(args, "artist");
        c.Subtitle = Text(args, "subtitle");
        c.Badge = Text(args, "badge_label", c.Name == "tts" ? "🗣 正在朗读" : "♪ 正在播放");
        c.Voice = Text(args, "voice");
        if (!c.ModeOverride) c.Mode = Text(args, "marquee_mode", "flash_then_banner");
        c.Policy = Text(args, "music_policy", "pause");
        c.Index = (int)Number(args, "chunk_index");
        c.Count = (int)Number(args, "total_chunks");
        c.Duration = Number(args, "duration_ms");
        if (!c.VolumeOverride) c.Volume = (int)Math.Clamp(Number(args, "volume_pct", 80), 0, 100);
        c.Cues = args.TryGetProperty("subtitles", out var cues) && cues.ValueKind == JsonValueKind.Array
            ? cues.EnumerateArray().Select(cue => new Cue(Number(cue, "start_ms"), Number(cue, "end_ms"), Text(cue, "text"))).ToArray()
            : [];
    }

    private void Post(Channel c, MediaPlayer player, Action action)
    {
        if (closed) return;
        _ = dispatcher.InvokeAsync(() => { if (!closed && c.Player == player) action(); });
    }

    private void Act(Channel c, string action, JsonElement args, string reason)
    {
        if (c.Player is not MediaPlayer player) return;
        switch (action)
        {
            case "status": return;
            case "toggle": Act(c, c.State == "paused" ? "resume" : "pause", args, reason); return;
            case "pause":
                c.UserPaused = true;
                player.Pause();
                Publish(c, "paused", reason);
                if (c == speech) ApplyFocus();
                break;
            case "resume":
                c.UserPaused = false;
                ApplyFocus();
                if (!Blocked(c)) Publish(c, "playing", reason);
                break;
            case "stop":
                Publish(c, "stopped", reason);
                Finish(c);
                break;
            case "seek":
                if (player.PlaybackSession.CanSeek)
                    player.PlaybackSession.Position = TimeSpan.FromMilliseconds(Math.Clamp(Number(args, "position_ms"), 0, c.Duration > 0 ? c.Duration : 86_400_000));
                break;
            case "volume":
                c.Volume = (int)Math.Clamp(Number(args, "volume_pct", c.Volume), 0, 100);
                c.VolumeOverride = true;
                Publish(c, c.State, reason);
                break;
            case "marquee":
                c.Mode = Text(args, "marquee_mode", "flash_then_banner");
                c.ModeOverride = true;
                break;
        }
        Render();
    }

    private bool Blocked(Channel c) => c.UserPaused || (c == music && speech.Player != null && !speech.UserPaused && speech.Policy == "pause");
    private void ApplyFocus()
    {
        if (music.Player is MediaPlayer player)
        {
            if (Blocked(music)) player.Pause(); else player.Play();
            player.SystemMediaTransportControls.IsEnabled = speech.Player == null;
        }
        if (speech.Player is MediaPlayer speechPlayer && !speech.UserPaused) speechPlayer.Play();
        Render();
    }
    private void Finish(Channel c)
    {
        DisposePlayer(c);
        c.State = "idle";
        if (!HasPlayback) timer.Stop();
        if (c == speech) ApplyFocus();
        Render();
    }
    private void Render()
    {
        if (closed) return;
        var now = DateTime.UtcNow;
        var target = speech.Player != null && !speech.UserPaused && speech.Policy == "duck" ? 0.15 : 1;
        var increment = Math.Clamp((now - gainAt).TotalMilliseconds / 500, 0, 1) * 0.85;
        duckGain += Math.Clamp(target - duckGain, -increment, increment);
        gainAt = now;
        if (music.Player != null) music.Player.Volume = music.Volume / 100.0 * duckGain;
        if (speech.Player != null) speech.Player.Volume = speech.Volume / 100.0;
        var c = Selected;
        if (c.Player == null)
        {
            overlay?.Dispose();
            overlay = null;
            return;
        }
        if (capturing || !desktopAvailable || c.Mode == "silent")
        {
            overlay?.Hide();
            return;
        }
        overlay ??= new MusicMarquee(action => Act(Selected, action, default, "user_clicked"));
        var position = Position(c);
        var details = CurrentCue(c, position);
        if (details.Length == 0) details = c.Subtitle;
        var label = c.State switch { "buffering" => "◌ 缓冲中", "paused" => "❚❚ 已暂停", _ => c.Badge };
        overlay.Update(c.Name == "tts", c.Mode, c.State, label, c.Title, details, position, c.Duration, (now - c.Started).TotalSeconds, taskMarquee.VisibleBottom);
    }
    private static long Position(Channel c) => (long)(c.Player?.PlaybackSession.Position.TotalMilliseconds ?? 0);
    private static string CurrentCue(Channel c, long at) =>
        c.Cues.LastOrDefault(cue => cue.Start <= at && at < cue.End)?.Text ?? "";

    private static object Snapshot(Channel c)
    {
        if (c.Player == null) return new { state = "idle" };
        var position = Position(c);
        var cue = CurrentCue(c, position);
        return new { session_id = c.Session, revision = c.Revision, state = c.Name == "tts" && c.State == "playing" ? "speaking" : c.State, title = c.Title, artist = c.Artist,
            voice = c.Voice, chunk_index = c.Index, total_chunks = c.Count, position_ms = position, duration_ms = c.Duration,
            volume_pct = c.Volume, marquee_mode = c.Mode, current_lyric = cue, current_sentence = cue };
    }
    private void Publish(Channel c, string state, string reason, string error = "")
    {
        c.State = state;
        if (c.Player is MediaPlayer player)
            player.SystemMediaTransportControls.PlaybackStatus = state switch
            {
                "playing" => MediaPlaybackStatus.Playing, "paused" => MediaPlaybackStatus.Paused,
                "buffering" => MediaPlaybackStatus.Changing, _ => MediaPlaybackStatus.Stopped
            };
        _ = EmitAsync(new { channel = c.Name, session_id = c.Session, chunk_index = c.Index, revision = c.Revision, state, reason,
            position_ms = Position(c), duration_ms = c.Duration, volume_pct = c.Volume, error });
        Render();
    }
    private async Task EmitAsync(object value)
    {
        try { await emit(value); }
        catch (Exception error) when (error is IOException or OperationCanceledException or ObjectDisposedException) { }
    }
    public void Dispose()
    {
        closed = true;
        timer.Stop();
        SystemEvents.SessionSwitch -= OnSessionSwitch;
        overlay?.Dispose();
        DisposePlayer(speech);
        DisposePlayer(music);
    }
    private static void DisposePlayer(Channel c)
    {
        var player = c.Player;
        c.Player = null;
        c.Playlist = null;
        c.SpeechItems.Clear();
        if (player == null) return;
        player.SystemMediaTransportControls.IsEnabled = false;
        player.Dispose();
    }
    private static string Text(JsonElement json, string key, string fallback = "") =>
        json.ValueKind == JsonValueKind.Object && json.TryGetProperty(key, out var value) &&
        value.ValueKind == JsonValueKind.String && value.GetString() is { Length: > 0 } text ? text : fallback;
    private static long Number(JsonElement json, string key, long fallback = 0) =>
        json.ValueKind == JsonValueKind.Object && json.TryGetProperty(key, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetInt64(out var number) ? number : fallback;
}

