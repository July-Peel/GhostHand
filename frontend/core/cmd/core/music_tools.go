package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

type cachedTrack struct {
	track         musicsource.Track
	used, expires time.Time
}
type musicSession struct {
	link       *helperLink
	id         string
	stream     *audioStream
	args       proto.AudioArgs
	source     string
	selection  musicSelection
	retrying   bool
	startEvent *proto.AudioState
	started    chan string
	endWork    func()
	generation uint64
}

type musicRetry struct {
	// An asynchronous retry can replace only the session that failed to decode.
	expectedSession *musicSession
	selection       musicSelection
	generation      uint64
}

type musicSelection struct {
	candidates []musicsource.Track
	tried      []musicsource.PlaybackChoice
}

const musicTransferRetries = 3

func (s *musicSelection) reject(choice musicsource.PlaybackChoice, err error) {
	if musicsource.IsTrialAudio(err) {
		// Once this platform/source returns a preview for this recording,
		// its other quality URLs are also unsuitable for this candidate.
		choice.Quality = ""
	}
	s.tried = append(slices.Clone(s.tried), choice)
}

func (s *musicSelection) resolve(ctx context.Context, registry *musicsource.Registry, quality string) (musicsource.Resolved, error) {
	var failures []error
	for len(s.candidates) > 0 {
		result, err := registry.Resolve(ctx, s.candidates[0], quality, s.tried...)
		if err == nil {
			return result, nil
		}
		if ctx.Err() != nil || err.Error() == string(proto.ErrMusicNoSource) {
			return musicsource.Resolved{}, err
		}
		failures = append(failures, err)
		s.candidates, s.tried = s.candidates[1:], nil
	}
	if len(failures) == 1 {
		return musicsource.Resolved{}, failures[0]
	}
	var summary strings.Builder
	summary.WriteString(string(proto.ErrMusicResolveFailed))
	for i, err := range failures {
		detail := strings.TrimPrefix(err.Error(), string(proto.ErrMusicResolveFailed)+": ")
		limit := 950 / len(failures)
		if len(detail) > limit {
			limit -= len("…")
			for !utf8.RuneStart(detail[limit]) {
				limit--
			}
			detail = detail[:limit] + "…"
		}
		fmt.Fprintf(&summary, " | 候选 %d: %s", i+1, detail)
	}
	return musicsource.Resolved{}, errors.New(summary.String())
}

func verifyMusicSource(ctx context.Context, req proto.MusicSourceVerifyPayload) proto.MusicSourceVerifyReply {
	ctx, cancel := context.WithTimeout(ctx, 100*time.Second)
	defer cancel()
	validator := musicsource.Validator{Network: musicsource.NetworkFromEnvironment(), Environment: musicScriptEnvironment()}
	report := validator.Verify(ctx, req.Script, req.Platforms, req.CheckLossless)
	raw, err := json.Marshal(report)
	if len(raw) > proto.MaxMusicVerifyReport {
		report.Logs = nil
		raw, err = json.Marshal(report)
	}
	if err != nil || len(raw) > proto.MaxMusicVerifyReport {
		return proto.MusicSourceVerifyReply{ID: req.ID, Error: "无法编码节点验证报告"}
	}
	return proto.MusicSourceVerifyReply{ID: req.ID, Report: raw}
}

func (a *agent) executeAudio(ctx context.Context, call proto.MCPCall) proto.MCPResult {
	result := proto.MCPResult{TaskID: call.TaskID, CallID: call.CallID}
	if a.audio == nil {
		result.Error = string(proto.ErrCapUnsupported)
		return result
	}
	args, err := proto.ValidateAudio(call.Tool, call.Arguments)
	if err != nil {
		result.Error = err.Error()
		return result
	}
	var value any
	switch call.Tool {
	case proto.ToolMusicSearch:
		value, err = a.audio.searchMusic(ctx, args)
	case proto.ToolMusicDownload:
		value, err = a.downloadMusic(ctx, args)
	case proto.ToolMusicPlay:
		value, err = a.playMusic(ctx, args, musicRetry{})
	case proto.ToolMusicControl:
		value, err = a.controlAudio(ctx, "music", args)
	case proto.ToolTTSSpeak:
		value, err = a.speak(ctx, args)
	case proto.ToolTTSControl:
		value, err = a.controlSpeech(ctx, args)
	case proto.ToolTTSVoices:
		value = a.audio.voices(args.Locale)
	}
	if err != nil {
		result.Error = err.Error()
	} else {
		result.Data, err = json.Marshal(value)
		if err != nil || len(result.Data) > proto.MaxToolDataSize {
			result.Data = nil
			result.Error = string(proto.ErrInternal)
		}
	}
	return result
}
func (r *audioRuntime) remember(registry *musicsource.Registry, tracks []musicsource.Track) {
	now := time.Now()
	r.tracksMu.Lock()
	defer r.tracksMu.Unlock()
	// An in-flight search can finish after its source registry was replaced.
	active, release := r.manager.Acquire()
	release()
	if active != registry {
		return
	}
	for key, item := range r.tracks {
		if now.After(item.expires) {
			delete(r.tracks, key)
		}
	}
	for _, track := range tracks {
		r.tracks[track.ID] = cachedTrack{track, now, now.Add(30 * time.Minute)}
	}
	for len(r.tracks) > 200 {
		var oldest time.Time
		id := ""
		for key, item := range r.tracks {
			if id == "" || item.used.Before(oldest) {
				oldest, id = item.used, key
			}
		}
		delete(r.tracks, id)
	}
}
func (r *audioRuntime) searchMusic(ctx context.Context, args proto.AudioArgs) (any, error) {
	registry, release, err := r.acquireMusic(ctx)
	if err != nil {
		return nil, err
	}
	defer release()
	result := registry.Search(ctx, strings.TrimSpace(args.Keyword), args.Platform, args.Page, args.Limit)
	if ctx.Err() != nil {
		return nil, ctx.Err()
	}
	r.remember(registry, result.Tracks)
	if len(result.Tracks) == 0 {
		return nil, errors.New(string(proto.ErrMusicNotFound))
	}
	return map[string]any{"keyword": args.Keyword, "active_sources": registry.Names(), "tracks": result.Tracks, "total": result.Total}, nil
}

func (r *audioRuntime) musicTracks(ctx context.Context, registry *musicsource.Registry, args proto.AudioArgs) ([]musicsource.Track, error) {
	if args.TrackID != "" {
		r.tracksMu.Lock()
		cached, ok := r.tracks[args.TrackID]
		now := time.Now()
		if ok && now.Before(cached.expires) {
			cached.used = now
			r.tracks[args.TrackID] = cached
			r.tracksMu.Unlock()
			return []musicsource.Track{cached.track}, nil
		}
		r.tracksMu.Unlock()
		if args.Keyword == "" {
			return nil, errors.New(string(proto.ErrMusicNotFound))
		}
	}
	if args.SongID != "" {
		fields := map[string]any{"id": args.SongID, "name": args.Title, "singer": args.Artist}
		if track, ok := musicsource.NewTrack(args.Platform, fields); ok {
			return []musicsource.Track{track}, nil
		}
	}
	limit := 3
	if args.TrackID != "" || args.SongID != "" {
		limit = 1
	}
	tracks := registry.FindOriginalTracks(ctx, args.Keyword, args.Quality, limit)
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if len(tracks) == 0 {
		return nil, errors.New(string(proto.ErrMusicNotFound))
	}
	r.remember(registry, tracks)
	return tracks, nil
}
func cleanFilename(raw string) string {
	name := strings.Map(func(r rune) rune {
		if r < 32 || strings.ContainsRune(`\/:*?"<>|`, r) {
			return '_'
		}
		return r
	}, raw)
	name = strings.Trim(name, ". ")
	stem, _, _ := strings.Cut(strings.ToUpper(name), ".")
	if slices.Contains([]string{"CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"}, stem) {
		name = "_" + name
	}
	chars := []rune(name)
	return string(chars[:min(len(chars), 120)])
}
func (a *agent) audioFolder(ctx context.Context, dir string) (string, error) {
	if dir != "" {
		if !filepath.IsAbs(dir) {
			return "", errors.New("save_dir must be absolute")
		}
		return filepath.Clean(dir), nil
	}
	if currentPlatform() == proto.Android {
		return "/sdcard/Music/GhostHand", nil
	}
	reply, err := a.platform.callHelper(ctx, "", "audio.folder", nil)
	if err == nil {
		var path string
		if json.Unmarshal(reply.Data, &path) == nil && filepath.IsAbs(path) {
			return path, nil
		}
	}
	return "", fmt.Errorf("%s: user Music directory is unavailable", proto.ErrPlayerUnavailable)
}

func atomicAudioFile(path string, overwrite bool, write func(io.Writer) error) error {
	if err := os.MkdirAll(filepath.Dir(path), 0755); err != nil {
		return err
	}
	f, err := os.CreateTemp(filepath.Dir(path), ".ghosthand-audio-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	if err := write(f); err != nil {
		f.Close()
		return err
	}
	if err := errors.Join(f.Sync(), f.Close()); err != nil {
		return err
	}
	if overwrite {
		return replaceAudioFile(f.Name(), path)
	}
	return installAudioFile(f.Name(), path)
}
func trackFile(dir, name string, track musicsource.Track, format string) string {
	if name == "" {
		name = strings.Trim(strings.Join([]string{track.Artist, track.Title}, " - "), " -")
	}
	name = cleanFilename(name)
	if name == "" {
		name = "GhostHand"
	}
	suffix := "." + format
	if !strings.HasSuffix(strings.ToLower(name), suffix) {
		name += suffix
	}
	return filepath.Join(dir, name)
}
func (a *agent) notifyMedia(ctx context.Context, path string) {
	if currentPlatform() == proto.Android {
		scan, cancel := context.WithTimeout(ctx, 2*time.Second)
		defer cancel()
		_, _ = a.platform.callHelper(scan, "", "audio.scan", map[string]string{"path": path})
	}
}
func openAudioInput(path string) (*os.File, os.FileInfo, error) {
	info, err := os.Stat(path)
	if err != nil {
		return nil, nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, nil, errors.New("path is not a regular file")
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, nil, err
	}
	opened, err := f.Stat()
	if err != nil || !opened.Mode().IsRegular() || !os.SameFile(info, opened) {
		f.Close()
		return nil, nil, errors.New("file changed while opening")
	}
	return f, opened, nil
}

func (a *agent) downloadMusic(ctx context.Context, args proto.AudioArgs) (any, error) {
	r := a.audio
	registry, release, err := r.acquireMusic(ctx)
	if err != nil {
		return nil, err
	}
	defer release()
	candidates, err := r.musicTracks(ctx, registry, args)
	if err != nil {
		return nil, err
	}
	dir, err := a.audioFolder(ctx, args.SaveDir)
	if err != nil {
		return nil, err
	}
	selection := musicSelection{candidates: candidates}
	var resolved musicsource.Resolved
	var path string
	var transferErr error
	for retry := 0; ; retry++ {
		resolved, err = selection.resolve(ctx, registry, args.Quality)
		if err != nil {
			if transferErr != nil {
				err = fmt.Errorf("%s: %w", proto.ErrMusicDownloadFailed, errors.Join(transferErr, err))
			}
			return nil, err
		}
		path, transferErr = downloadResolvedMusic(registry, &resolved, dir, args)
		if transferErr == nil {
			break
		}
		if retry == musicTransferRetries || !errors.Is(transferErr, errInvalidMusicTransfer) || ctx.Err() != nil {
			return nil, fmt.Errorf("%s: %w", proto.ErrMusicDownloadFailed, transferErr)
		}
		selection.reject(resolved.Choice, transferErr)
	}
	r.remember(registry, []musicsource.Track{resolved.Track})
	a.notifyMedia(ctx, path)
	lyricPath := ""
	if args.IncludeLyric {
		lyricCtx, cancel := context.WithTimeout(ctx, 4*time.Second)
		text := resolved.Lyrics(lyricCtx)
		cancel()
		if text != "" {
			candidate := strings.TrimSuffix(path, filepath.Ext(path)) + ".lrc"
			err = atomicAudioFile(candidate, args.Overwrite, func(w io.Writer) error { _, err := io.WriteString(w, text); return err })
			if err == nil {
				lyricPath = candidate
			}
		}
	}
	track := resolved.Track
	return map[string]any{"status": "ok", "track_id": track.ID, "title": track.Title, "artist": track.Artist, "platform": track.Platform, "resolved_by_source": resolved.Source,
		"requested_quality": args.Quality, "actual_quality": resolved.Quality, "format": resolved.Audio.Format, "file_path": path, "lyric_path": lyricPath,
		"size_bytes": resolved.Audio.Size, "bitrate_kbps": resolved.BitrateKbps, "duration_ms": track.DurationMS, "is_original": track.IsOriginal, "version_tag": track.VersionTag}, nil
}

var errInvalidMusicTransfer = errors.New("invalid or incomplete music transfer")

func downloadResolvedMusic(registry *musicsource.Registry, resolved *musicsource.Resolved, dir string, args proto.AudioArgs) (string, error) {
	defer resolved.Audio.Body.Close()
	if resolved.Audio.Size > maxAudioBytes {
		return "", errors.New("audio exceeds download size limit")
	}
	path := trackFile(dir, args.Filename, resolved.Track, resolved.Audio.Format)
	err := atomicAudioFile(path, args.Overwrite, func(w io.Writer) error {
		if resolved.Audio.Size >= 0 {
			_, err := io.CopyN(w, resolved.Audio.Body, resolved.Audio.Size)
			if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
				return fmt.Errorf("%w: %w", errInvalidMusicTransfer, err)
			}
			return err
		}
		size, err := io.Copy(w, io.LimitReader(resolved.Audio.Body, maxAudioBytes+1))
		if err != nil {
			if errors.Is(err, io.ErrUnexpectedEOF) {
				return fmt.Errorf("%w: %w", errInvalidMusicTransfer, err)
			}
			return err
		}
		if size > maxAudioBytes {
			return fmt.Errorf("%w: audio exceeds download size limit", errInvalidMusicTransfer)
		}
		if err := registry.CheckResolvedSize(resolved, size); err != nil {
			return fmt.Errorf("%w: %w", errInvalidMusicTransfer, err)
		}
		return nil
	})
	return path, err
}

var lyricTag = regexp.MustCompile(`\[(\d{1,3}):(\d{2}(?:\.\d{1,3})?)\]`)

func lyricCues(text string) []proto.AudioSubtitle {
	var cues []proto.AudioSubtitle
	for _, line := range strings.Split(text, "\n") {
		tags := lyricTag.FindAllStringSubmatchIndex(line, 12)
		if len(tags) == 0 {
			continue
		}
		label := strings.TrimSpace(line[tags[len(tags)-1][1]:])
		if label == "" {
			continue
		}
		for _, tag := range tags {
			m, _ := strconv.ParseInt(line[tag[2]:tag[3]], 10, 64)
			sec, _ := strconv.ParseFloat(line[tag[4]:tag[5]], 64)
			cues = append(cues, proto.AudioSubtitle{StartMS: m*60000 + int64(sec*1000), Text: label})
			if len(cues) >= 1500 {
				break
			}
		}
		if len(cues) >= 1500 {
			break
		}
	}
	slices.SortStableFunc(cues, func(a, b proto.AudioSubtitle) int {
		if a.StartMS < b.StartMS {
			return -1
		}
		if a.StartMS > b.StartMS {
			return 1
		}
		return 0
	})
	for i := range cues {
		cues[i].EndMS = cues[i].StartMS + 10000
		if i+1 < len(cues) {
			cues[i].EndMS = cues[i+1].StartMS
		}
	}
	return cues
}

func (a *agent) stageMusicPlayback(ctx context.Context, registry *musicsource.Registry, args proto.AudioArgs, selection *musicSelection) (musicsource.Resolved, *audioStream, string, string, error) {
	r := a.audio
	var lastTransfer error
	for retry := 0; ; retry++ {
		transfer, cancel := context.WithTimeout(r.ctx, 3*time.Minute)
		detach := context.AfterFunc(ctx, cancel)
		resolved, err := selection.resolve(transfer, registry, args.Quality)
		if err != nil {
			detach()
			cancel()
			return musicsource.Resolved{}, nil, "", "", errors.Join(lastTransfer, err)
		}

		var savedPath string
		var archive func(string)
		if args.SaveLocal {
			dir, err := a.audioFolder(ctx, "")
			if err != nil {
				detach()
				cancel()
				resolved.Audio.Body.Close()
				return musicsource.Resolved{}, nil, "", "", err
			}
			savedPath = trackFile(dir, "", resolved.Track, resolved.Audio.Format)
			archive = func(cached string) {
				err := atomicAudioFile(savedPath, false, func(w io.Writer) error {
					f, err := os.Open(cached)
					if err != nil {
						return err
					}
					defer f.Close()
					_, err = io.Copy(w, f)
					return err
				})
				if err == nil {
					a.notifyMedia(r.ctx, savedPath)
				} else {
					slog.Warn("archive played music failed", "path", savedPath, "error", err)
				}
			}
		}
		audio := resolved.Audio
		if audio.Size >= 0 {
			detach()
			stream, address, err := r.proxy.stage(transfer, cancel, audio.Body, audio.Size, audio.MIME, archive)
			return resolved, stream, address, savedPath, err
		}

		// The player cannot safely start from an unverified chunked body.
		// Use a short transfer deadline here so another source can take over.
		deadline := time.AfterFunc(25*time.Second, cancel)
		stream, address, err := r.proxy.stageVerified(transfer, cancel, audio.Body, audio.Size, audio.MIME, archive, func(size int64) error {
			return registry.CheckResolvedSize(&resolved, size)
		})
		if err != nil {
			deadline.Stop()
			detach()
			return musicsource.Resolved{}, nil, "", "", err
		}
		select {
		case <-stream.finished:
			err = stream.err
		case <-ctx.Done():
			err = ctx.Err()
		}
		deadline.Stop()
		detach()
		if err == nil {
			return resolved, stream, address, savedPath, nil
		}
		r.proxy.release(stream, false)
		if retry == musicTransferRetries || ctx.Err() != nil {
			return musicsource.Resolved{}, nil, "", "", err
		}
		lastTransfer = err
		selection.reject(resolved.Choice, err)
	}
}

func (a *agent) playMusic(ctx context.Context, args proto.AudioArgs, retry musicRetry) (any, error) {
	defer a.power.AcquireWork("music playback setup")()
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	r := a.audio
	if retry.generation == 0 {
		r.playerMu.Lock()
		if retry.expectedSession != nil {
			retry.generation = retry.expectedSession.generation
		} else {
			r.musicGeneration++
			retry.generation = r.musicGeneration
		}
		r.playerMu.Unlock()
	}
	link := a.platform.helperLink()
	if retry.expectedSession != nil && link != retry.expectedSession.link {
		return nil, context.Canceled
	}
	if link == nil || !link.audio {
		return nil, errors.New(string(proto.ErrPlayerUnavailable))
	}
	id, err := proto.NewID()
	if err != nil {
		return nil, err
	}
	session := &musicSession{link: link, id: id, args: args, generation: retry.generation, started: make(chan string, 1)}
	var streamURL, mimeType, quality, savedPath, lyric, picture, format string
	var sizeBytes int64
	var bitrateKbps float64
	track := musicsource.Track{}
	if args.Path != "" {
		if !filepath.IsAbs(args.Path) {
			return nil, errors.New("path must be absolute")
		}
		file, info, err := openAudioInput(args.Path)
		if err != nil {
			return nil, err
		}
		var magic [64]byte
		n, _ := file.ReadAt(magic[:], 0)
		format, mimeType = musicsource.AudioFormat(magic[:n])
		sizeBytes = info.Size()
		if mimeType == "" {
			file.Close()
			return nil, errors.New(string(proto.ErrPlaybackDecodeFailed))
		}
		track.Title = strings.TrimSuffix(filepath.Base(args.Path), filepath.Ext(args.Path))
		session.stream, streamURL, err = r.proxy.file(file, mimeType, info.Size())
		if err != nil {
			return nil, err
		}
		if args.ShowLyric == nil || *args.ShowLyric {
			if f, _, err := openAudioInput(strings.TrimSuffix(args.Path, filepath.Ext(args.Path)) + ".lrc"); err == nil {
				raw, _ := io.ReadAll(io.LimitReader(f, 128<<10))
				f.Close()
				lyric = string(raw)
			}
		}
	} else {
		registry, release, err := r.acquireMusic(ctx)
		if err != nil {
			return nil, err
		}
		defer release()
		selection := retry.selection
		if len(selection.candidates) == 0 {
			selection.candidates, err = r.musicTracks(ctx, registry, args)
			if err != nil {
				return nil, err
			}
		}
		resolved, stream, address, archivePath, err := a.stageMusicPlayback(ctx, registry, args, &selection)
		if err != nil {
			return nil, err
		}
		session.stream, streamURL, savedPath = stream, address, archivePath
		session.source, quality, mimeType = resolved.Source, resolved.Quality, resolved.Audio.MIME
		format, sizeBytes, bitrateKbps = resolved.Audio.Format, resolved.Audio.Size, resolved.BitrateKbps
		selection.reject(resolved.Choice, nil)
		session.selection = selection
		r.remember(registry, []musicsource.Track{resolved.Track})
		if args.ShowLyric == nil || *args.ShowLyric {
			limit, end := context.WithTimeout(ctx, 1200*time.Millisecond)
			lyric = resolved.Lyrics(limit)
			end()
		}
		coverCtx, done := context.WithTimeout(ctx, 600*time.Millisecond)
		picture = resolved.Picture(coverCtx)
		done()
		track = resolved.Track
	}
	volume := 80
	if args.Volume != nil {
		volume = *args.Volume
	}
	cues := lyricCues(lyric)
	var subtitleParts []string
	if track.Artist != "" {
		subtitleParts = append(subtitleParts, track.Artist)
	}
	if quality != "" {
		subtitleParts = append(subtitleParts, strings.ToUpper(quality))
	}
	play := proto.AudioPlay{Channel: "music", SessionID: id, StreamURL: streamURL, MIMEType: mimeType, Title: track.Title, Artist: track.Artist, Subtitle: strings.Join(subtitleParts, " · "), BadgeLabel: "♪ 正在播放", VolumePct: volume, DurationMS: track.DurationMS, MarqueeMode: args.Marquee, Subtitles: cues}
	r.musicCommandMu.Lock()
	r.playerMu.Lock()
	if link != a.platform.helperLink() || ctx.Err() != nil || r.musicGeneration != retry.generation ||
		(retry.expectedSession != nil && r.music != retry.expectedSession) {
		r.playerMu.Unlock()
		r.musicCommandMu.Unlock()
		r.proxy.release(session.stream, false)
		return nil, context.Canceled
	}
	r.musicStarting = session
	r.playerMu.Unlock()
	reply, playErr := a.audioRPCOn(ctx, link, "audio.play", play)
	r.playerMu.Lock()
	r.musicStarting = nil
	if playErr == nil && link != a.platform.helperLink() {
		playErr = context.Canceled
	}
	retryCurrent := retry.expectedSession
	if playErr == nil {
		if r.music != nil {
			r.closeMusic(r.music, true)
			r.music = nil
		}
		event := session.startEvent
		session.startEvent = nil
		if event != nil && event.State == "error" {
			playErr = errors.New(string(proto.ErrPlaybackDecodeFailed))
			retryCurrent = nil
		} else {
			r.music = session
			r.setMusicActive(session, true)
			if event != nil {
				a.applyMusicStateLocked(session, *event)
			}
		}
	}
	r.playerMu.Unlock()
	r.musicCommandMu.Unlock()
	if playErr != nil {
		r.proxy.release(session.stream, false)
		if ctx.Err() != nil && link.audioQueue {
			go a.stopHelperAudio(link, "music", session.id, 0)
		}
		if session.source != "" && strings.Contains(playErr.Error(), string(proto.ErrPlaybackDecodeFailed)) {
			retry.selection = session.selection
			retry.expectedSession = retryCurrent
			return a.playMusic(ctx, args, retry)
		}
		return nil, playErr
	}
	engine := "winrt_mediaplayer"
	if currentPlatform() == proto.Android {
		engine = "media3_exoplayer"
	}
	status := waitAudioStart(ctx, session.started, reply)
	if status == "error" {
		return nil, errors.New(string(proto.ErrPlaybackDecodeFailed))
	}
	return map[string]any{"status": status, "engine": engine, "marquee_mode": args.Marquee, "track_id": track.ID, "title": track.Title, "artist": track.Artist, "album": track.Album, "platform": track.Platform,
		"resolved_by_source": session.source, "actual_quality": quality, "duration_ms": track.DurationMS, "volume_pct": volume, "has_lyric": len(cues) > 0, "pic": picture, "saved_path": savedPath,
		"format": format, "size_bytes": sizeBytes, "bitrate_kbps": bitrateKbps, "is_original": track.IsOriginal, "version_tag": track.VersionTag}, nil
}

func notifyAudioStart(started chan string, state string) {
	if state != "buffering" {
		select {
		case started <- state:
		default:
		}
	}
}

func waitAudioStart(ctx context.Context, started <-chan string, reply json.RawMessage) string {
	select {
	case state := <-started:
		return state
	default:
	}
	var status proto.AudioState
	if json.Unmarshal(reply, &status) == nil && status.State != "" && status.State != "buffering" {
		return status.State
	}
	timer := time.NewTimer(2 * time.Second)
	defer timer.Stop()
	select {
	case state := <-started:
		return state
	case <-ctx.Done():
	case <-timer.C:
	}
	return "buffering"
}
func (r *audioRuntime) setMusicActive(session *musicSession, active bool) {
	if active && session.endWork == nil {
		release := r.power.AcquireWork("music playback")
		endUse := r.beginMusicUse()
		session.endWork = func() { endUse(); release() }
	} else if !active && session.endWork != nil {
		session.endWork()
		session.endWork = nil
	}
}

func (r *audioRuntime) closeMusic(session *musicSession, cache bool) {
	r.proxy.release(session.stream, cache)
	r.setMusicActive(session, false)
}

func (a *agent) audioRPC(ctx context.Context, method string, params any) (json.RawMessage, error) {
	return a.audioRPCOn(ctx, a.platform.helperLink(), method, params)
}
func (a *agent) audioRPCOn(ctx context.Context, link *helperLink, method string, params any) (json.RawMessage, error) {
	reply, err := a.platform.callHelperLink(ctx, link, "", method, params)
	if err != nil {
		if strings.Contains(err.Error(), string(proto.ErrPlaybackDecodeFailed)) {
			return nil, err
		}
		return nil, fmt.Errorf("%s: %w", proto.ErrPlayerUnavailable, err)
	}
	return reply.Data, nil
}

func (a *agent) stopHelperAudio(link *helperLink, channel, session string, revision int) {
	ctx, cancel := context.WithTimeout(a.audio.ctx, 2*time.Second)
	defer cancel()
	_, _ = a.audioRPCOn(ctx, link, "audio.control", map[string]any{
		"channel": channel, "action": "stop", "session_id": session, "revision": revision,
	})
}

func (a *agent) controlAudio(ctx context.Context, channel string, args proto.AudioArgs) (any, error) {
	r := a.audio
	if channel == "music" && args.Action != "status" {
		r.musicCommandMu.Lock()
		defer r.musicCommandMu.Unlock()
		if args.Action == "stop" {
			r.playerMu.Lock()
			r.musicGeneration++
			r.playerMu.Unlock()
		}
	}
	if link := a.platform.helperLink(); args.Action == "status" && (link == nil || !link.audio) {
		return map[string]string{"state": "idle"}, nil
	}
	method := "audio.control"
	if args.Action == "marquee" {
		method = "audio.overlay"
	}
	data, err := a.audioRPC(ctx, method, map[string]any{"channel": channel, "action": args.Action, "position_ms": args.Position, "volume_pct": args.Volume, "marquee_mode": args.Marquee})
	if err == nil && args.Action == "stop" && channel == "music" {
		r.playerMu.Lock()
		if r.music != nil {
			r.closeMusic(r.music, true)
			r.music = nil
		}
		r.playerMu.Unlock()
	}
	return data, err
}
