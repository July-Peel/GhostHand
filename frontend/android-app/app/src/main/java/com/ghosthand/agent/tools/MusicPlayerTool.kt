package com.ghosthand.agent.tools

import android.content.Context
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.SystemClock
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.session.MediaSession
import com.ghosthand.agent.ipc.ToolError
import com.ghosthand.agent.ipc.array
import com.ghosthand.agent.ipc.number
import com.ghosthand.agent.ipc.string
import com.ghosthand.agent.overlay.MusicMarqueeOverlay
import com.ghosthand.agent.overlay.OverlayWindowHost
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.*
import kotlin.math.min

internal data class MediaBadge(
    val title: String, val subtitle: String, val paused: Boolean, val token: android.media.session.MediaSession.Token,
)

@OptIn(UnstableApi::class)
internal class MusicPlayerTool(
    private val context: Context,
    private val scope: CoroutineScope,
    private val emit: (JsonObject) -> Unit,
    private val notification: (MediaBadge?) -> Unit,
) : AutoCloseable {
    private class Channel(val name: String, val player: ExoPlayer) {
        var info: JsonObject? = null
        val speechItems = mutableMapOf<Int, JsonObject>()
        var waitingChunk = false
        var volumeOverride = false
        var modeOverride: String? = null
        var state = "idle"
        var userPaused = false
        var flashAt = 0L
        var volume = 80
        var focusLost = false
        var listener: Player.Listener? = null
        var attributes = AudioAttributes.DEFAULT
    }
    private val music = Channel("music", ExoPlayer.Builder(context).build())
    private val tts = Channel("tts", ExoPlayer.Builder(context).build())
    private val selected get() = if (tts.info != null) tts else music
    private var decorated: Channel? = null
    private var session: MediaSession? = null
    private var overlay: MusicMarqueeOverlay? = null
    private var target: Context? = null
    private var taskVisible = false
    private var capturing = false
    private var gain = 1f
    private var adjustedAt = SystemClock.elapsedRealtime()
    private var badge: MediaBadge? = null
    private var adjusting = false
    private var renderJob: Job? = null

    private fun startRendering() {
        if (renderJob == null) {
            renderJob = scope.launch {
                while (isActive) {
                    delay(125)
                    render()
                }
            }
        }
    }

    suspend fun execute(method: String, args: JsonObject): JsonElement {
        when (method) {
            "audio.clipboard" -> {
                val clip = ClipboardTool(context).manage(buildJsonObject { put("action", "get") })
                val text = clip.string("text")
                if (text.length > 40_000) throw ToolError("E_TTS_FILE_UNREADABLE: 剪贴板文本过长，请使用文件路径")
                return JsonPrimitive(text)
            }
            "audio.folder" -> return JsonPrimitive("/sdcard/Music/GhostHand")
            "audio.scan" -> {
                MediaScannerConnection.scanFile(context, arrayOf(args.string("path")), null, null)
                return buildJsonObject { put("ok", true) }
            }
        }
        val channel = if (args.string("channel") == "tts") tts else music
        when (method) {
            "audio.play" -> play(channel, args)
            "audio.enqueue", "audio.dequeue" -> editQueue(channel, args, append = method == "audio.enqueue")
            "audio.control" -> {
                if (args.string("channel") == "all") {
                    act(tts, args.string("action"), "mcp_call", args)
                    act(music, args.string("action"), "mcp_call", args)
                    return buildJsonObject { put("music", status(music)); put("tts", status(tts)) }
                }
                val expected = args.string("session_id")
                if (expected.isNotEmpty() && (channel.info?.string("session_id") != expected ||
                    channel.info?.number("revision") != args.number("revision"))) throw ToolError("E_AUDIO_QUEUE_STALE")
                act(channel, args.string("action"), "mcp_call", args)
            }
            "audio.overlay" -> act(channel, "marquee", "mcp_call", args)
            else -> throw ToolError("E_CAP_UNSUPPORTED")
        }
        return status(channel)
    }

    private fun mediaItem(info: JsonObject): MediaItem {
        val uri = Uri.parse(info.string("stream_url"))
        if (uri.scheme != "http" || uri.host != "127.0.0.1" || uri.path?.startsWith("/stream/") != true) {
            throw ToolError("E_PLAYBACK_DECODE_FAILED")
        }
        return MediaItem.Builder().setUri(uri).setMimeType(info.string("mime_type"))
            .setMediaId(info.number("chunk_index").toString())
            .setMediaMetadata(MediaMetadata.Builder().setTitle(info.string("title"))
                .setArtist(info.string("artist", info.string("subtitle"))).build()).build()
    }

    private fun play(c: Channel, info: JsonObject) {
        val item = mediaItem(info)
        val continuing = c.info?.string("session_id") == info.string("session_id")
        if (!continuing) {
            c.flashAt = SystemClock.elapsedRealtime()
            c.volumeOverride = false
            c.modeOverride = null
            c.userPaused = false
        }
        c.speechItems.clear()
        if (c === tts) c.speechItems[info.number("chunk_index")] = info
        c.waitingChunk = false
        c.listener?.let { c.player.removeListener(it) }
        c.info = info
        c.focusLost = false
        if (!c.volumeOverride) c.volume = info.number("volume_pct", 80).coerceIn(0, 100)
        c.state = "buffering"
        c.attributes = AudioAttributes.Builder().setUsage(C.USAGE_MEDIA)
            .setContentType(if (c === tts) C.AUDIO_CONTENT_TYPE_SPEECH else C.AUDIO_CONTENT_TYPE_MUSIC).build()
        c.player.setWakeMode(C.WAKE_MODE_LOCAL)
        c.player.setMediaItem(item)
        val listener = object : Player.Listener {
            override fun onPlaybackStateChanged(playbackState: Int) {
                val active = c.info ?: return
                if (active.string("session_id") != info.string("session_id") || active.number("revision") != info.number("revision")) return
                when (playbackState) {
                    Player.STATE_IDLE -> {
                        if (c.state != "buffering") {
                            publish(c, "stopped", "user_clicked")
                            finish(c)
                        }
                    }
                    Player.STATE_BUFFERING -> publish(c, "buffering", "mcp_call")
                    Player.STATE_READY -> publish(c, when {
                        c.focusLost || !c.player.playWhenReady -> "paused"
                        c.player.isPlaying -> "playing"
                        else -> "buffering"
                    }, "mcp_call")
                    Player.STATE_ENDED -> {
                        publish(c, "ended", "track_ended")
                        if (c === tts && active.number("chunk_index") + 1 < active.number("total_chunks")) {
                            c.waitingChunk = true
                            c.state = "buffering"
                            render()
                        } else finish(c)
                    }
                }
            }

            override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
                val current = c.info ?: return
                val index = mediaItem?.mediaId?.toIntOrNull() ?: return
                val next = c.speechItems[index] ?: return
                if (c !== tts || index == current.number("chunk_index")) return
                c.waitingChunk = false
                c.info = next
                if (!c.volumeOverride) c.volume = next.number("volume_pct", c.volume).coerceIn(0, 100)
                while (c.player.currentMediaItemIndex > 0) {
                    val previous = c.player.getMediaItemAt(0).mediaId.toIntOrNull()
                    c.player.removeMediaItem(0)
                    if (previous != null) c.speechItems.remove(previous)
                }
                applyFocus()
                val state = if (c.userPaused) "paused" else if (c.player.isPlaying) "playing" else "buffering"
                publish(c, state, "chunk_started")
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                if (c.info != null && isPlaying) publish(c, "playing", "mcp_call")
            }

            override fun onPlayWhenReadyChanged(ready: Boolean, reason: Int) {
                if (c.info == null || adjusting) return
                when (reason) {
                    Player.PLAY_WHEN_READY_CHANGE_REASON_AUDIO_FOCUS_LOSS -> {
                        c.focusLost = !ready
                        publish(c, if (ready) "playing" else "paused", "audio_focus_lost")
                        if (c === tts) applyFocus()
                    }
                    Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST -> {
                        c.userPaused = !ready
                        publish(c, if (ready) "playing" else "paused", "user_clicked")
                        if (c === tts) applyFocus()
                    }
                }
            }

            override fun onPlaybackSuppressionReasonChanged(reason: Int) {
                if (c.info == null || adjusting) return
                val lost = reason != Player.PLAYBACK_SUPPRESSION_REASON_NONE
                if (c.focusLost == lost) return
                c.focusLost = lost
                publish(c, if (lost) "paused" else "buffering", "audio_focus_lost")
                if (c === tts) applyFocus()
            }

            override fun onPlayerError(error: PlaybackException) {
                publish(c, "error", "decode_error", "E_PLAYBACK_DECODE_FAILED")
                finish(c)
            }
        }
        c.listener = listener
        c.player.addListener(listener)
        try {
            updateMediaSession()
            render()
            applyFocus()
            c.player.prepare()
            publish(c, if (c.player.playWhenReady) "buffering" else "paused", "mcp_call")
            startRendering()
        } catch (_: Exception) {
            finish(c)
            throw ToolError("E_PLAYER_UNAVAILABLE")
        }
    }

    private fun editQueue(c: Channel, args: JsonObject, append: Boolean) {
        val current = c.info ?: throw ToolError("E_AUDIO_QUEUE_STALE")
        val index = args.number("chunk_index")
        val player = c.player
        if (c !== tts || current.string("session_id") != args.string("session_id") ||
            current.number("revision") != args.number("revision") || index != current.number("chunk_index") + 1 ||
            (player.currentMediaItem?.mediaId?.toIntOrNull() ?: -1) >= index) {
            throw ToolError("E_AUDIO_QUEUE_STALE")
        }
        if (append) {
            val item = mediaItem(args)
            val waiting = c.waitingChunk
            if (index !in c.speechItems) {
                c.speechItems[index] = args
                try { player.addMediaItem(item) }
                catch (failure: Exception) { c.speechItems.remove(index); throw failure }
            }
            if (waiting && c.waitingChunk) {
                val target = (0 until player.mediaItemCount).firstOrNull { player.getMediaItemAt(it).mediaId == item.mediaId }
                if (target != null) {
                    c.waitingChunk = false
                    player.seekToDefaultPosition(target)
                    applyFocus()
                }
            }
        } else {
            val target = (0 until player.mediaItemCount).firstOrNull { player.getMediaItemAt(it).mediaId == index.toString() }
            if (target != null) player.removeMediaItem(target)
            c.speechItems.remove(index)
        }
    }

    private fun setPlaying(c: Channel, play: Boolean) {
        val previous = adjusting
        adjusting = true
        try { c.player.playWhenReady = play && c.info != null }
        finally { adjusting = previous }
    }

    private fun applyFocus() {
        val speech = tts.info
        val policy = speech?.string("music_policy").orEmpty().ifBlank { "pause" }
        val speechFocus = speech != null && !tts.userPaused
        val allowMusic = !speechFocus || policy != "pause" && !tts.focusLost
        // A transient focus loss suppresses audio while keeping playWhenReady
        // set, so the owner can resume as soon as the platform restores focus.
        val playMusic = music.info != null && !music.userPaused && allowMusic &&
            (!music.focusLost || (!speechFocus && music.player.playWhenReady))
        val previous = adjusting
        adjusting = true
        try {
            if (speechFocus) {
                music.player.setAudioAttributes(music.attributes, false)
                tts.player.setAudioAttributes(tts.attributes, true)
            } else {
                tts.player.setAudioAttributes(tts.attributes, false)
                music.player.setAudioAttributes(music.attributes, true)
            }
            setPlaying(music, playMusic)
            if (speech != null) {
                setPlaying(tts, speechFocus && (!tts.focusLost || tts.player.playWhenReady))
                if (speechFocus && !tts.player.playWhenReady) {
                    tts.focusLost = true
                    setPlaying(music, false)
                }
            }
        } finally { adjusting = previous }
        if (music.info != null && music.state !in setOf("ended", "stopped", "error")) {
            val state = if (!music.player.playWhenReady || music.focusLost) "paused" else if (music.player.isPlaying) "playing" else "buffering"
            if (state != music.state) publish(music, state, "audio_focus")
        }
        render()
    }

    private fun act(c: Channel, action: String, reason: String, args: JsonObject = buildJsonObject {} ) {
        if (c.info == null) return
        when (action) {
            "status" -> return
            "toggle" -> act(c, if (c.state == "paused") "resume" else "pause", reason)
            "pause" -> {
                c.userPaused = true
                setPlaying(c, false)
                if (c === tts) applyFocus()
                publish(c, "paused", reason)
            }
            "resume" -> {
                c.userPaused = false
                c.focusLost = false
                applyFocus()
                if (c.player.playWhenReady) publish(c, "playing", reason)
            }
            "stop" -> {
                publish(c, "stopped", reason)
                finish(c)
            }
            "seek" -> c.player.seekTo(args.number("position_ms").toLong().coerceAtLeast(0))
            "volume" -> {
                c.volume = args.number("volume_pct", c.volume).coerceIn(0, 100)
                c.volumeOverride = true
                publish(c, c.state, reason)
            }
            "marquee" -> c.modeOverride = args.string("marquee_mode")
        }
        render()
    }

    fun local(action: String) = act(selected, action, "user_clicked")

    fun taskVisible(visible: Boolean) { taskVisible = visible; render() }

    fun setCaptureHidden(hidden: Boolean): Boolean {
        val hadWindows = overlay?.hasWindows == true
        capturing = hidden
        render()
        return hadWindows
    }
    fun refreshOverlay() = render()

    fun windowConfigurationChanged() {
        overlay?.remove()
        overlay = null
        target = null
        render()
    }

    private fun updateMediaSession() {
        val active = selected.takeIf { it.info != null }
        if (decorated !== active) {
            session?.release()
            session = active?.let { MediaSession.Builder(context, it.player).setId("ghosthand-audio").build() }
            decorated = active
        }
    }

    private fun finish(c: Channel) {
        c.listener?.let { c.player.removeListener(it) }
        c.listener = null
        c.info = null
        c.speechItems.clear()
        c.waitingChunk = false
        c.state = "idle"
        c.player.stop()
        c.player.clearMediaItems()
        c.player.setWakeMode(C.WAKE_MODE_NONE)
        updateMediaSession()
        applyFocus()
        if (music.info == null && tts.info == null) {
            renderJob?.cancel()
            renderJob = null
        }
    }

    private fun duration(c: Channel) = c.player.duration.takeIf { it > 0 } ?: c.info?.number("duration_ms", 0)?.toLong() ?: 0L

    private fun line(c: Channel): String {
        val at = c.player.currentPosition
        return (c.info?.array("subtitles")?.lastOrNull {
            it is JsonObject && it.number("start_ms").toLong() <= at && at < it.number("end_ms").toLong()
        } as? JsonObject)?.string("text").orEmpty()
    }

    private fun status(c: Channel) = buildJsonObject {
        val info = c.info
        put("state", if (c.name == "tts" && c.state == "playing") "speaking" else c.state)
        if (info != null) {
            for (key in listOf("session_id", "revision", "title", "artist", "voice", "chunk_index", "total_chunks")) info[key]?.let { put(key, it) }
            put("marquee_mode", (c.modeOverride ?: info.string("marquee_mode")).ifBlank { "flash_then_banner" })
            put("position_ms", c.player.currentPosition)
            put("duration_ms", duration(c))
            put("volume_pct", c.volume)
            put(if (c === tts) "current_sentence" else "current_lyric", line(c))
        }
    }

    private fun publish(c: Channel, state: String, reason: String, error: String = "") {
        val info = c.info ?: return
        c.state = state
        emit(buildJsonObject {
            put("channel", c.name)
            put("session_id", info.string("session_id"))
            put("chunk_index", info.number("chunk_index"))
            put("revision", info.number("revision"))
            put("state", state)
            put("reason", reason)
            put("position_ms", c.player.currentPosition)
            put("duration_ms", duration(c))
            put("volume_pct", c.volume)
            put("error", error)
        })
        render()
    }

    private fun render() {
        val now = SystemClock.elapsedRealtime()
        val desired = if (!tts.userPaused && !tts.focusLost && tts.info?.string("music_policy") == "duck") 0.15f else 1f
        val step = min(1f, (now - adjustedAt) / 500f) * 0.85f
        gain += (desired - gain).coerceIn(-step, step)
        adjustedAt = now
        music.player.volume = music.volume / 100f * gain
        tts.player.volume = tts.volume / 100f
        val active = selected
        val info = active.info
        val accessible = OverlayWindowHost.contextFor(context)
        if (accessible !== target) {
            overlay?.remove()
            target = accessible
            overlay = accessible?.let { MusicMarqueeOverlay(OverlayWindowHost(it), ::local) }
        }
        val mediaInfo = if (info == null) null else session?.let { activeSession ->
            MediaBadge(info.string("title"), info.string("subtitle"), active.state == "paused", activeSession.platformToken)
        }
        if (badge != mediaInfo) { badge = mediaInfo; notification(badge) }
        if (info == null || capturing || context.getSystemService(android.app.KeyguardManager::class.java)?.isKeyguardLocked == true) {
            overlay?.remove()
            return
        }
        val label = when (active.state) {
            "paused" -> "❚❚ 已暂停"
            "buffering" -> "◌ 缓冲中"
            else -> info.string("badge_label").ifBlank { if (active === tts) "🗣 正在朗读" else "♪ 正在播放" }
        }
        overlay?.show(active === tts, active.state, (active.modeOverride ?: info.string("marquee_mode")).ifBlank { "flash_then_banner" }, info.string("title"),
            line(active).ifBlank { info.string("subtitle") }, label, active.player.currentPosition,
            duration(active), now - active.flashAt, taskVisible)
    }

    fun disconnect() {
        finish(music)
        finish(tts)
    }

    override fun close() {
        renderJob?.cancel()
        renderJob = null
        overlay?.remove()
        session?.release()
        tts.player.release()
        music.player.release()
    }
}

