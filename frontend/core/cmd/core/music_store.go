package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"runtime/debug"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"ghosthand/launcher/state"
	"ghosthand/proto"
	"ghosthand/proto/edgetts"
	"ghosthand/proto/musicsource"
)

type audioRuntime struct {
	ctx              context.Context
	power            *powerGovernor
	loadGate         chan struct{}
	loaded           atomic.Bool
	useMu            sync.Mutex
	musicUsers       int
	lastMusicUseAt   time.Time
	eviction         *time.Timer
	dir              string
	manager          musicsource.Manager
	tts              atomic.Pointer[proto.TTSConfigSyncPayload]
	clock            atomic.Int64
	syncMu           sync.Mutex
	snapshot         proto.MusicSourceSyncResultPayload
	tracksMu         sync.Mutex
	tracks           map[string]cachedTrack
	proxy            *audioProxy
	playerMu         sync.Mutex
	musicCommandMu   sync.Mutex
	musicGeneration  uint64
	music            *musicSession
	musicStarting    *musicSession
	speech           *speechSession
	speechGeneration uint64
}

func (a *agent) initAudio(ctx context.Context) error {
	p := currentPlatform()
	if p != proto.Windows && p != proto.Android {
		return nil
	}
	dir, err := audioDataDirectory()
	if err != nil {
		return err
	}
	if err := os.MkdirAll(dir, 0700); err != nil {
		return err
	}
	proxy, err := newAudioProxy(ctx, dir)
	if err != nil {
		return err
	}
	r := &audioRuntime{ctx: ctx, power: a.power, dir: dir, loadGate: make(chan struct{}, 1), tracks: make(map[string]cachedTrack), proxy: proxy}
	proxy.power = a.power
	r.tts.Store(configFromDisk(dir))
	r.snapshot.LoadedSources = []proto.LoadedMusicSourceStatus{}
	if bundle, err := r.readMusicBundle(); err == nil {
		r.snapshot.AppliedBundleHash = bundle.BundleHash
		for _, item := range bundle.Sources {
			platforms := make(map[string]proto.MusicPlatformCaps)
			for _, name := range item.VerifiedPlatforms {
				platforms[name] = proto.MusicPlatformCaps{}
			}
			r.snapshot.LoadedSources = append(r.snapshot.LoadedSources, proto.LoadedMusicSourceStatus{
				ID: item.ID, Name: item.Name, SHA256: item.SHA256, State: "pending", Sources: platforms,
			})
		}
	}
	context.AfterFunc(ctx, r.closeMusicSources)
	a.audio = r
	a.platform.mu.Lock()
	events := make(chan helperAudioEvent, 64)
	a.platform.audioEvents = events
	a.platform.audioDisconnected = r.onHelperDisconnected
	a.platform.mu.Unlock()
	go func() {
		for {
			select {
			case <-ctx.Done():
				return
			case event := <-events:
				if event.link == a.platform.helperLink() {
					a.audioEvent(event.link, event.state)
				}
			}
		}
	}()
	return nil
}
func (r *audioRuntime) onHelperDisconnected(link *helperLink) {
	r.playerMu.Lock()
	defer r.playerMu.Unlock()
	if s := r.music; s != nil && s.link == link {
		r.music = nil
		r.closeMusic(s, false)
	}
	if s := r.speech; s != nil && s.link == link {
		r.speech = nil
		r.endSpeech(s)
	}
}

func configFromDisk(dir string) *proto.TTSConfigSyncPayload {
	cfg := edgetts.Defaults()
	if raw, err := os.ReadFile(filepath.Join(dir, "tts_config.json")); err == nil {
		var saved proto.TTSConfigSyncPayload
		if json.Unmarshal(raw, &saved) == nil && saved.Hash() == saved.ConfigSHA256 && edgetts.ValidateConfig(saved) == nil {
			return &saved
		}
	}
	return &cfg
}
func (r *audioRuntime) syncTTS(cfg proto.TTSConfigSyncPayload) proto.TTSSyncResult {
	result := proto.TTSSyncResult{ConfigSHA256: cfg.ConfigSHA256}
	err := edgetts.ValidateConfig(cfg)
	if err == nil && cfg.ConfigSHA256 != cfg.Hash() {
		err = errors.New("TTS configuration checksum mismatch")
	}
	if err == nil {
		raw, _ := json.Marshal(cfg)
		err = state.WriteFile(filepath.Join(r.dir, "tts_config.json"), raw)
	}
	if err != nil {
		result.Error = err.Error()
	} else {
		r.tts.Store(&cfg)
	}
	return result
}
func validBundle(b proto.MusicSourceSyncPayload) error {
	if len(b.Sources) > proto.MaxMusicSources || proto.MusicBundleHash(b.Sources) != b.BundleHash {
		return errors.New("invalid music bundle hash or size")
	}
	seen := map[string]bool{}
	for _, item := range b.Sources {
		if item.ID == "" || seen[item.ID] || len(item.SHA256) != 64 {
			return errors.New("invalid or duplicate source entry")
		}
		seen[item.ID] = true
		if item.Script != "" && (musicsource.CheckScript(item.Script) != nil || proto.SHA256([]byte(item.Script)) != item.SHA256) {
			return fmt.Errorf("music script checksum mismatch: %s", item.ID)
		}
	}
	return nil
}
func (a *agent) syncMusic(ctx context.Context, b proto.MusicSourceSyncPayload) proto.MusicSourceSyncResultPayload {
	defer a.power.AcquireWork("music sync")()
	r := a.audio
	if err := r.lockMusicLoad(ctx); err != nil {
		return r.musicSyncFailure(b.OperationID, err)
	}
	defer r.unlockMusicLoad()
	defer r.beginMusicUse()()
	fail := func(err error) proto.MusicSourceSyncResultPayload {
		return r.musicSyncFailure(b.OperationID, err)
	}
	if err := validBundle(b); err != nil {
		return fail(err)
	}
	previous := map[string]string{}
	if raw, err := os.ReadFile(filepath.Join(r.dir, "music_sources.json")); err == nil {
		var old proto.MusicSourceSyncPayload
		if json.Unmarshal(raw, &old) == nil {
			for _, item := range old.Sources {
				previous[item.SHA256] = item.Script
			}
		}
	}
	for i := range b.Sources {
		item := &b.Sources[i]
		if item.Script == "" {
			item.Script = previous[item.SHA256]
			if item.Script == "" {
				script, err := a.fetchMusic(ctx, item.FetchURL)
				if err != nil {
					return fail(err)
				}
				item.Script = script
			}
		}
		item.FetchURL = ""
		if err := musicsource.CheckScript(item.Script); err != nil || proto.SHA256([]byte(item.Script)) != item.SHA256 {
			return fail(fmt.Errorf("music script checksum mismatch: %s", item.ID))
		}
	}
	// Only the node's local allowlist can authorize private destinations.
	b.AllowedHosts = nil
	network := musicsource.NetworkFromEnvironment()
	if b.ProxyURL != "" {
		if err := musicsource.ValidateProxyURL(b.ProxyURL); err != nil {
			return fail(err)
		}
		network.ProxyURL = b.ProxyURL
	}
	path := filepath.Join(r.dir, "music_sources.json")
	pending := path + ".pending"
	raw, err := json.Marshal(b)
	if err != nil {
		return fail(err)
	}
	if err := state.WriteFile(pending, raw); err != nil {
		return fail(err)
	}
	defer os.Remove(pending)

	registry, statuses := musicsource.Build(ctx, b.Sources, musicScriptEnvironment(), network)
	if err := ctx.Err(); err != nil {
		registry.Close()
		return fail(err)
	}
	count := len(registry.Names())
	if count == 0 && len(statuses) != 0 {
		registry.Close()
		details := []string{"没有音源完成初始化"}
		for _, source := range statuses {
			reason := source.Error
			if source.UpdateAlert != nil {
				reason = source.UpdateAlert.Log
			}
			if reason != "" {
				details = append(details, fmt.Sprintf("%s：%.200s", source.Name, reason))
			}
		}
		return fail(errors.New(strings.Join(details, "\n")))
	}
	if err := replaceAudioFile(pending, path); err != nil {
		registry.Close()
		return fail(err)
	}
	stateName := "synced"
	if count < len(statuses) {
		stateName = "partial"
	}
	result := proto.MusicSourceSyncResultPayload{OperationID: b.OperationID, AppliedBundleHash: b.BundleHash,
		State: stateName, Detail: fmt.Sprintf("%d/%d 音源已加载", count, len(statuses)), LoadedSources: statuses, AppliedAt: time.Now().UnixMilli()}
	r.tracksMu.Lock()
	r.manager.Swap(registry)
	r.syncMu.Lock()
	changed := r.snapshot.AppliedBundleHash != b.BundleHash
	r.snapshot = result
	r.syncMu.Unlock()
	if changed {
		clear(r.tracks)
	}
	r.tracksMu.Unlock()
	r.loaded.Store(true)
	if changed && len(b.Sources) == 0 {
		// Reclaim the retired sandboxes even while playback keeps the governor active.
		go debug.FreeOSMemory()
	}
	return result
}

func (r *audioRuntime) musicSyncFailure(operationID string, err error) proto.MusicSourceSyncResultPayload {
	r.syncMu.Lock()
	defer r.syncMu.Unlock()
	result := r.snapshot
	result.OperationID, result.State, result.Detail = operationID, "failed", err.Error()
	return result
}

func musicScriptEnvironment() string {
	if currentPlatform() == proto.Android {
		return "mobile"
	}
	return "desktop"
}

func (r *audioRuntime) readMusicBundle() (proto.MusicSourceSyncPayload, error) {
	var bundle proto.MusicSourceSyncPayload
	raw, err := os.ReadFile(filepath.Join(r.dir, "music_sources.json"))
	if err != nil {
		return bundle, err
	}
	if err := json.Unmarshal(raw, &bundle); err != nil {
		return bundle, err
	}
	if err := validBundle(bundle); err != nil {
		return bundle, err
	}
	for _, source := range bundle.Sources {
		if source.Script == "" {
			return bundle, errors.New("music source script missing from disk")
		}
	}
	return bundle, nil
}

func (r *audioRuntime) lockMusicLoad(ctx context.Context) error {
	select {
	case r.loadGate <- struct{}{}:
		if err := ctx.Err(); err != nil {
			r.unlockMusicLoad()
			return err
		}
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (r *audioRuntime) unlockMusicLoad() { <-r.loadGate }

func (r *audioRuntime) acquireMusic(ctx context.Context) (*musicsource.Registry, func(), error) {
	end := r.beginMusicUse()
	if err := ctx.Err(); err != nil {
		end()
		return nil, nil, err
	}
	if r.loaded.Load() {
		registry, release := r.manager.Acquire()
		return registry, func() { release(); end() }, nil
	}
	if err := r.lockMusicLoad(ctx); err != nil {
		end()
		return nil, nil, err
	}
	defer r.unlockMusicLoad()
	if !r.loaded.Load() {
		bundle, err := r.readMusicBundle()
		network := musicsource.NetworkFromEnvironment()
		if err != nil {
			bundle.Sources = nil
		} else if bundle.ProxyURL != "" && musicsource.ValidateProxyURL(bundle.ProxyURL) == nil {
			network.ProxyURL = bundle.ProxyURL
		}
		registry, _ := musicsource.Build(ctx, bundle.Sources, musicScriptEnvironment(), network)
		if err := ctx.Err(); err != nil {
			registry.Close()
			end()
			return nil, nil, err
		}
		r.manager.Swap(registry)
		r.loaded.Store(true)
	}
	registry, release := r.manager.Acquire()
	return registry, func() { release(); end() }, nil
}

func (r *audioRuntime) beginMusicUse() func() {
	r.useMu.Lock()
	r.musicUsers++
	if r.eviction != nil {
		r.eviction.Stop()
		r.eviction = nil
	}
	r.useMu.Unlock()
	return func() {
		r.useMu.Lock()
		defer r.useMu.Unlock()
		r.musicUsers--
		r.lastMusicUseAt = time.Now()
		if r.musicUsers != 0 || r.ctx.Err() != nil {
			return
		}
		deadline := r.lastMusicUseAt.Add(3 * time.Minute)
		var timer *time.Timer
		timer = time.AfterFunc(time.Until(deadline), func() {
			if err := r.lockMusicLoad(r.ctx); err != nil {
				return
			}
			r.useMu.Lock()
			evict := r.eviction == timer && r.musicUsers == 0
			if evict {
				r.eviction = nil
				r.loaded.Store(false)
				r.manager.Evict()
			}
			r.useMu.Unlock()
			r.unlockMusicLoad()
			if evict {
				r.power.reclaimMemory()
			}
		})
		r.eviction = timer
	}
}

func (r *audioRuntime) closeMusicSources() {
	r.loadGate <- struct{}{}
	defer r.unlockMusicLoad()
	r.useMu.Lock()
	defer r.useMu.Unlock()
	if r.eviction != nil {
		r.eviction.Stop()
		r.eviction = nil
	}
	r.loaded.Store(false)
	r.manager.Evict()
}

func (r *audioRuntime) pruneIdle() {
	now := time.Now()
	r.tracksMu.Lock()
	for key, item := range r.tracks {
		if !now.Before(item.expires) {
			delete(r.tracks, key)
		}
	}
	r.tracksMu.Unlock()
	registry, release := r.manager.Acquire()
	registry.PruneCatalog(now)
	release()
	r.proxy.pruneExpired(now)
}

func (a *agent) fetchMusic(ctx context.Context, path string) (string, error) {
	cfg := a.cfg.Load()
	parsed, err := url.Parse(path)
	if err != nil || parsed.IsAbs() || parsed.Host != "" || !strings.HasPrefix(parsed.Path, "/api/agent/music/sources/") {
		return "", errors.New("invalid signed script path")
	}
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, "GET", cfg.Server+path, nil)
	if err != nil {
		return "", err
	}
	req.Header.Set("Authorization", "Bearer "+cfg.Token)
	req.Header.Set("X-GhostHand-Device", cfg.DeviceID)
	client := *a.client
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	resp, err := client.Do(req)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return "", fmt.Errorf("fetch script HTTP %d", resp.StatusCode)
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, proto.MaxMusicScript+1))
	return string(raw), err
}
