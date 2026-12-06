package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf8"

	"ghosthand/proto"
	"ghosthand/proto/edgetts"
	"golang.org/x/text/encoding/simplifiedchinese"
)

type speechSession struct {
	endWork            func()
	link               *helperLink
	id, title, saveDir string
	args               proto.AudioArgs
	chunks             []string
	pipeline           *edgetts.Pipeline
	ctx                context.Context
	cancel             context.CancelFunc
	stream             *audioStream
	next               *audioStream
	nextConfig         string
	prefetch           context.CancelFunc
	queueEpoch         int
	revision           int
	nativeQueue        bool
	seeking            bool
	dequeueing         bool
	awaitingChunk      bool
	nextError          error
	index              int
	volume             *int
	marquee            string
}

func (r *audioRuntime) readSpeech(ctx context.Context, s *speechSession, index int) (edgetts.Chunk, error) {
	for attempt := 0; attempt < 3; attempt++ {
		chunk, err := s.pipeline.Read(ctx, index)
		if chunk.ConfigKey == "" || ctx.Err() != nil || chunk.ConfigKey == r.speechConfig(s.args).Hash() {
			return chunk, err
		}
		s.pipeline.Invalidate(index)
	}
	return edgetts.Chunk{}, errors.New("朗读配置在合成期间持续更新")
}

func (a *agent) controllerSpeech(ctx context.Context, cfg proto.TTSConfigSyncPayload, text, style string) (edgetts.Chunk, error) {
	current := a.cfg.Load()
	payload, _ := json.Marshal(map[string]string{"text": text, "style": style, "voice": cfg.Voice, "rate": cfg.Rate, "pitch": cfg.Pitch})
	request, err := http.NewRequestWithContext(ctx, "POST", current.Server+"/api/agent/tts/synthesize", bytes.NewReader(payload))
	if err != nil {
		return edgetts.Chunk{}, err
	}
	request.Header.Set("Authorization", "Bearer "+current.Token)
	request.Header.Set("X-GhostHand-Device", current.DeviceID)
	request.Header.Set("Content-Type", "application/json")
	client := *a.client
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	response, err := client.Do(request)
	if err != nil {
		return edgetts.Chunk{}, err
	}
	defer response.Body.Close()
	if response.StatusCode != 200 {
		var diagnostic struct{ Error string }
		_ = json.NewDecoder(io.LimitReader(response.Body, 4096)).Decode(&diagnostic)
		if strings.HasPrefix(diagnostic.Error, string(proto.ErrTTSAuthFailed)) {
			return edgetts.Chunk{}, errors.New(diagnostic.Error)
		}
		return edgetts.Chunk{}, fmt.Errorf("speech relay HTTP %d: %s", response.StatusCode, diagnostic.Error)
	}
	var chunk edgetts.Chunk
	err = json.NewDecoder(io.LimitReader(response.Body, 12<<20)).Decode(&chunk)
	if err == nil && len(chunk.Audio) == 0 {
		err = errors.New("speech relay returned no audio")
	}
	return chunk, err
}

func (r *audioRuntime) voices(locale string) any {
	c := r.tts.Load()
	return map[string]any{"voice": c.Voice, "voice_label": edgetts.VoiceName(c.Voice), "rate": c.Rate, "pitch": c.Pitch, "volume_pct": c.VolumePct, "voices": edgetts.Voices(locale)}
}

func (a *agent) speechText(ctx context.Context, args proto.AudioArgs) (string, string, error) {
	title := args.Title
	switch {
	case args.Clipboard:
		value, err := a.audioRPC(ctx, "audio.clipboard", nil)
		if err != nil {
			return "", "", err
		}
		var text string
		if json.Unmarshal(value, &text) != nil {
			return "", "", errors.New("无法读取文本剪贴板")
		}
		if title == "" {
			title = "剪贴板"
		}
		return text, title, nil
	case args.File != "":
		unreadable := func(err error) (string, string, error) {
			return "", "", fmt.Errorf("%s: %w", proto.ErrTTSFileUnreadable, err)
		}
		ext := strings.ToLower(filepath.Ext(args.File))
		if !filepath.IsAbs(args.File) || (ext != ".txt" && ext != ".md" && ext != ".markdown" && ext != ".log" && ext != ".csv") {
			return unreadable(errors.New("需要本地文本文件的绝对路径"))
		}
		file, err := os.Open(args.File)
		if err != nil {
			return unreadable(err)
		}
		defer file.Close()
		st, err := file.Stat()
		if err != nil || !st.Mode().IsRegular() || st.Size() > 2<<20 {
			return unreadable(errors.New("文件必须为 2 MiB 以内的普通文本"))
		}
		raw, err := io.ReadAll(io.LimitReader(file, (2<<20)+1))
		if err != nil {
			return unreadable(err)
		}
		if len(raw) > 2<<20 || bytes.Contains(raw, []byte{0}) {
			return unreadable(errors.New("不是有效的 UTF-8 或 GBK 文本"))
		}
		if !utf8.Valid(raw) {
			raw, err = simplifiedchinese.GBK.NewDecoder().Bytes(raw)
			if err != nil || bytes.Contains(raw, []byte("\uFFFD")) {
				return unreadable(errors.New("不是有效的 UTF-8 或 GBK 文本"))
			}
		}
		if title == "" {
			title = filepath.Base(args.File)
		}
		return strings.TrimPrefix(string(raw), "\uFEFF"), title, nil
	default:
		if title == "" {
			title = "语音朗读"
		}
		return args.Text, title, nil
	}
}

func (r *audioRuntime) speechConfig(args proto.AudioArgs) proto.TTSConfigSyncPayload {
	cfg := *r.tts.Load()
	if args.Voice != "" {
		cfg.Voice = edgetts.VoiceID(args.Voice)
	}
	if args.Rate != "" {
		cfg.Rate = args.Rate
	} else if args.Style == "poetry" {
		cfg.Rate = "-8%"
	}
	if args.Pitch != "" {
		cfg.Pitch = args.Pitch
	}
	if args.Volume != nil {
		cfg.VolumePct = *args.Volume
	}
	if args.Policy != "" {
		cfg.MusicPolicy = args.Policy
	}
	if args.Marquee != "" {
		cfg.MarqueeMode = args.Marquee
	}
	return cfg
}
func (a *agent) speak(ctx context.Context, args proto.AudioArgs) (any, error) {
	r := a.audio
	link := a.platform.helperLink()
	if link == nil || !link.audio {
		return nil, errors.New(string(proto.ErrPlayerUnavailable))
	}
	text, title, err := a.speechText(ctx, args)
	if err != nil {
		return nil, err
	}
	if args.CleanMarkdown == nil || *args.CleanMarkdown {
		text = edgetts.CleanMarkdown(text)
	}
	chunks := edgetts.Split(text)
	if len(chunks) == 0 {
		return nil, fmt.Errorf("%s: 没有可朗读的文字", proto.ErrTTSSynthFailed)
	}
	initial := r.speechConfig(args)
	if err := edgetts.ValidateConfig(initial); err != nil {
		return nil, err
	}
	id, err := proto.NewID()
	if err != nil {
		return nil, err
	}
	keep, cancel := context.WithCancel(r.ctx)
	go func() {
		select {
		case <-keep.Done():
		case <-link.done:
			cancel()
		}
	}()
	session := &speechSession{link: link, id: id, title: title, args: args, chunks: chunks, ctx: keep, cancel: cancel, index: -1, volume: args.Volume, marquee: args.Marquee, nativeQueue: link.audioQueue}
	if args.SaveAudio != "" {
		if !filepath.IsAbs(args.SaveAudio) || !strings.EqualFold(filepath.Ext(args.SaveAudio), ".mp3") {
			cancel()
			return nil, errors.New("save_audio_path 必须是 .mp3 绝对路径")
		}
		session.saveDir, err = os.MkdirTemp(r.dir, "speech-*")
		if err != nil {
			cancel()
			return nil, err
		}
	}
	session.pipeline = edgetts.NewPipeline(keep, chunks, func(ctx context.Context, text string) (edgetts.Chunk, error) {
		defer a.power.AcquireWork("speech synthesis")()
		cfg := r.speechConfig(args)
		var chunk edgetts.Chunk
		var err error
		if cfg.Provider == "server_proxy" && strings.HasPrefix(cfg.EdgeEndpoint, "wss://") {
			chunk, err = a.controllerSpeech(ctx, cfg, text, args.Style)
		} else {
			chunk, err = (edgetts.Client{Config: cfg, ClockOffset: time.Duration(r.clock.Load())}).Synthesize(ctx, text, args.Style)
		}
		chunk.ConfigKey = cfg.Hash()
		if chunk.Voice == "" {
			chunk.Voice = cfg.Voice
		}
		return chunk, err
	})
	detach := context.AfterFunc(ctx, cancel)
	first, err := r.readSpeech(ctx, session, 0)
	detach()
	if err != nil {
		r.endSpeech(session)
		return nil, speechError(err)
	}
	r.playerMu.Lock()
	defer r.playerMu.Unlock()
	if err := a.startSpeechChunk(ctx, session, 0, first); err != nil {
		r.endSpeech(session)
		return nil, err
	}
	if r.speech != nil {
		r.endSpeech(r.speech)
	}
	r.speech = session
	r.setSpeechActive(session, true)
	a.queueSpeechLocked(session)
	return map[string]any{"status": "speaking", "title": title, "voice": first.Voice, "voice_label": edgetts.VoiceName(first.Voice), "rate": r.speechConfig(args).Rate, "total_chars": utf8.RuneCountInString(text),
		"total_chunks": len(chunks), "estimated_duration_ms": first.DurationMS * int64(len(chunks)), "music_policy_applied": r.speechConfig(args).MusicPolicy, "save_audio_path": args.SaveAudio}, nil
}

func speechError(err error) error {
	if strings.HasPrefix(err.Error(), string(proto.ErrTTSAuthFailed)) {
		return err
	}
	return fmt.Errorf("%s: %w", proto.ErrTTSSynthFailed, err)
}
func (r *audioRuntime) setSpeechActive(s *speechSession, active bool) {
	if active && s.endWork == nil {
		s.endWork = r.power.AcquireWork("speech playback")
	} else if !active && s.endWork != nil {
		s.endWork()
		s.endWork = nil
	}
}

func (r *audioRuntime) endSpeech(s *speechSession) {
	defer r.setSpeechActive(s, false)
	s.cancel()
	if s.pipeline != nil {
		s.pipeline.Close()
	}
	r.proxy.release(s.stream, false)
	r.proxy.release(s.next, false)
	if s.saveDir != "" {
		_ = os.RemoveAll(s.saveDir)
	}
}
func (a *agent) stageSpeechChunk(s *speechSession, index, revision int, chunk edgetts.Chunk) (*audioStream, proto.AudioPlay, error) {
	r := a.audio
	stream, path, err := r.proxy.bytes(chunk.Audio, "audio/mpeg")
	if err != nil {
		return nil, proto.AudioPlay{}, err
	}
	cfg := r.speechConfig(s.args)
	if s.volume != nil {
		cfg.VolumePct = *s.volume
	}
	if s.marquee != "" {
		cfg.MarqueeMode = s.marquee
	}
	if s.saveDir != "" {
		if err := os.WriteFile(filepath.Join(s.saveDir, fmt.Sprint(index)), chunk.Audio, 0600); err != nil {
			r.proxy.release(stream, false)
			return nil, proto.AudioPlay{}, err
		}
	}
	play := proto.AudioPlay{Channel: "tts", SessionID: s.id, ChunkIndex: index, Revision: revision, TotalChunks: len(s.chunks), StreamURL: path, MIMEType: "audio/mpeg", Title: s.title,
		Subtitle: fmt.Sprintf("%s · 第 %d/%d 段", edgetts.VoiceName(chunk.Voice), index+1, len(s.chunks)), BadgeLabel: "正在朗读 · " + edgetts.VoiceName(chunk.Voice), Voice: chunk.Voice,
		VolumePct: cfg.VolumePct, DurationMS: chunk.DurationMS, MusicPolicy: cfg.MusicPolicy, MarqueeMode: cfg.MarqueeMode, Subtitles: chunk.Subtitles}
	return stream, play, nil
}

func (a *agent) startSpeechChunk(ctx context.Context, s *speechSession, index int, chunk edgetts.Chunk) error {
	r := a.audio
	revision := s.revision + 1
	stream, play, err := a.stageSpeechChunk(s, index, revision, chunk)
	if err != nil {
		return err
	}
	if _, err := a.audioRPCOn(ctx, s.link, "audio.play", play); err != nil {
		r.proxy.release(stream, false)
		return err
	}
	s.cancelPrefetch()
	r.proxy.release(s.next, false)
	r.proxy.release(s.stream, false)
	s.next, s.nextConfig, s.nextError = nil, "", nil
	s.awaitingChunk = false
	s.stream, s.index, s.revision = stream, index, revision
	return nil
}
func (a *agent) controlSpeech(ctx context.Context, args proto.AudioArgs) (any, error) {
	r := a.audio
	if args.Action == "status" {
		return a.controlAudio(ctx, "tts", args)
	}
	r.playerMu.Lock()
	session := r.speech
	if args.Action == "next_chunk" || args.Action == "prev_chunk" {
		if session == nil {
			r.playerMu.Unlock()
			return map[string]string{"state": "idle"}, nil
		}
		index := session.index + 1
		if args.Action == "prev_chunk" {
			index = session.index - 1
		}
		index = max(0, min(len(session.chunks)-1, index))
		current, revision := session.index, session.revision
		if index != current {
			session.seeking = true
			if session.next == nil {
				session.cancelPrefetch()
			}
			defer func() {
				r.playerMu.Lock()
				defer r.playerMu.Unlock()
				if r.speech == session {
					session.seeking = false
					a.queueSpeechLocked(session)
				}
			}()
		}
		r.playerMu.Unlock()
		if index == current {
			return a.controlAudio(ctx, "tts", proto.AudioArgs{Action: "status"})
		}
		if err := a.advanceSpeech(ctx, session, revision, index); err != nil {
			return nil, err
		}
		return a.controlAudio(ctx, "tts", proto.AudioArgs{Action: "status"})
	}
	defer r.playerMu.Unlock()
	if args.Action == "stop" && session != nil {
		r.speech = nil
		defer r.endSpeech(session)
	}
	data, err := a.controlAudio(ctx, "tts", args)
	if err == nil && session != nil {
		if args.Action == "volume" {
			session.volume = args.Volume
		}
		if args.Action == "marquee" {
			session.marquee = args.Marquee
		}
	}
	return data, err
}
func (a *agent) advanceSpeech(ctx context.Context, s *speechSession, revision, index int) error {
	chunk, err := a.audio.readSpeech(ctx, s, index)
	if err != nil {
		return speechError(err)
	}
	r := a.audio
	r.playerMu.Lock()
	defer r.playerMu.Unlock()
	if r.speech != s || s.revision != revision {
		return nil
	}
	if err := a.startSpeechChunk(ctx, s, index, chunk); err != nil {
		return err
	}
	a.queueSpeechLocked(s)
	return nil
}
func (a *agent) retryMusic(session *musicSession) {
	r := a.audio
	ctx, cancel := context.WithTimeout(r.ctx, 75*time.Second)
	defer cancel()
	go func() {
		select {
		case <-ctx.Done():
		case <-session.link.done:
			cancel()
		}
	}()
	retry := musicRetry{expectedSession: session, track: session.track, tried: session.tried}
	if _, err := a.playMusic(ctx, session.args, retry); err != nil {
		r.playerMu.Lock()
		if r.music == session {
			r.music = nil
			r.closeMusic(session, false)
		}
		r.playerMu.Unlock()
	}
}

func (a *agent) applyMusicStateLocked(session *musicSession, st proto.AudioState) {
	r := a.audio
	switch st.State {
	case "playing", "buffering":
		r.setMusicActive(session, true)
	case "paused":
		r.setMusicActive(session, false)
	case "ended", "stopped":
		r.music = nil
		r.closeMusic(session, true)
	case "error":
		isDecode := st.Reason == "decode_error" || strings.Contains(st.Error, string(proto.ErrPlaybackDecodeFailed))
		if session.source == "" || !isDecode {
			r.music = nil
			r.closeMusic(session, false)
			return
		}
		if !session.retrying {
			session.retrying = true
			go a.retryMusic(session)
		}
	}
}

func (a *agent) audioEvent(link *helperLink, st proto.AudioState) {
	r := a.audio
	if st.Channel == "music" {
		r.playerMu.Lock()
		defer r.playerMu.Unlock()
		if starting := r.musicStarting; starting != nil && starting.link == link && starting.id == st.SessionID {
			switch st.State {
			case "playing", "buffering", "paused", "ended", "stopped", "error":
				starting.startEvent = &st
			}
			return
		}
		session := r.music
		if session == nil || session.link != link || session.id != st.SessionID {
			return
		}
		a.applyMusicStateLocked(session, st)
		return
	}
	if st.Channel != "tts" {
		return
	}
	r.playerMu.Lock()
	session := r.speech
	if session == nil || session.link != link || session.id != st.SessionID || (session.nativeQueue && session.revision != st.Revision) {
		r.playerMu.Unlock()
		return
	}
	if session.nativeQueue && st.ChunkIndex == session.index+1 && session.next != nil {
		r.proxy.release(session.stream, false)
		session.stream, session.next = session.next, nil
		session.nextConfig, session.nextError = "", nil
		session.awaitingChunk = false
		session.index = st.ChunkIndex
		if st.State != "ended" && st.State != "error" && st.State != "stopped" {
			a.queueSpeechLocked(session)
		}
	}
	if session.index != st.ChunkIndex {
		r.playerMu.Unlock()
		return
	}
	switch st.State {
	case "playing", "speaking", "buffering":
		r.setSpeechActive(session, true)
		r.playerMu.Unlock()
		return
	case "paused":
		r.setSpeechActive(session, false)
		r.playerMu.Unlock()
		return
	case "ended":
		if session.index+1 == len(session.chunks) {
			r.speech = nil
			r.playerMu.Unlock()
			go func() {
				defer r.endSpeech(session)
				if session.saveDir != "" && r.saveSpeech(session) == nil {
					a.notifyMedia(r.ctx, session.args.SaveAudio)
				}
			}()
			return
		}
		if session.nativeQueue {
			session.awaitingChunk = true
			if session.nextError != nil && !session.seeking {
				a.stopSpeechLocked(session)
			} else {
				a.queueSpeechLocked(session)
			}
			r.playerMu.Unlock()
			return
		}
		revision := session.revision
		r.playerMu.Unlock()
		go func() {
			if err := a.advanceSpeech(session.ctx, session, revision, st.ChunkIndex+1); err != nil {
				r.playerMu.Lock()
				if r.speech == session && session.revision == revision {
					a.stopSpeechLocked(session)
				}
				r.playerMu.Unlock()
			}
		}()
	case "error", "stopped":
		r.speech = nil
		r.endSpeech(session)
		r.playerMu.Unlock()
	default:
		r.playerMu.Unlock()
	}
}
func (r *audioRuntime) saveSpeech(s *speechSession) error {
	for i := range s.chunks {
		path := filepath.Join(s.saveDir, fmt.Sprint(i))
		if _, err := os.Stat(path); errors.Is(err, os.ErrNotExist) {
			chunk, err := r.readSpeech(s.ctx, s, i)
			if err != nil {
				return err
			}
			if err := os.WriteFile(path, chunk.Audio, 0600); err != nil {
				return err
			}
		}
	}
	return atomicAudioFile(s.args.SaveAudio, true, func(w io.Writer) error {
		for i := range s.chunks {
			f, err := os.Open(filepath.Join(s.saveDir, fmt.Sprint(i)))
			if err != nil {
				return err
			}
			_, err = io.Copy(w, f)
			f.Close()
			if err != nil {
				return err
			}
		}
		return nil
	})
}
