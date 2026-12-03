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
	ctx      context.Context
	dir      string
	manager  musicsource.Manager
	tts      atomic.Pointer[proto.TTSConfigSyncPayload]
	clock    atomic.Int64
	syncMu   sync.Mutex
	snapshot proto.MusicSourceSyncResultPayload
	tracksMu sync.Mutex
	tracks   map[string]cachedTrack
	proxy    *audioProxy
	playerMu sync.Mutex
	musicCommandMu sync.Mutex
	music    *musicSession
	musicStarting *musicSession
	speech   *speechSession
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
	r := &audioRuntime{ctx: ctx, dir: dir, tracks: make(map[string]cachedTrack), proxy: proxy}
	r.tts.Store(configFromDisk(dir))
	r.manager.Swap(&musicsource.Registry{})
	r.snapshot.LoadedSources = []proto.LoadedMusicSourceStatus{}
	if raw, err := os.ReadFile(filepath.Join(dir, "music_sources.json")); err == nil {
		var bundle proto.MusicSourceSyncPayload
		if json.Unmarshal(raw, &bundle) == nil && validBundle(bundle) == nil {
			r.snapshot = r.buildAndSwap(ctx, bundle, false)
		}
	}
	context.AfterFunc(ctx, func() { r.manager.Swap(&musicsource.Registry{}) })
	a.audio = r
	a.platform.mu.Lock()
	events:=make(chan helperAudioEvent,64)
	a.platform.audioEvents=events
	a.platform.audioDisconnected=r.onHelperDisconnected
	a.platform.mu.Unlock()
	go func(){
		for {
			select {
			case <-ctx.Done():return
			case event:=<-events:
				if event.link==a.platform.helperLink(){a.audioEvent(event.link,event.state)}
			}
		}
	}()
	return nil
}
func (r *audioRuntime) onHelperDisconnected(link *helperLink){
	r.playerMu.Lock()
	defer r.playerMu.Unlock()
	if s:=r.music;s!=nil&&s.link==link{
		r.music=nil
		r.proxy.release(s.stream,false)
	}
	if s:=r.speech;s!=nil&&s.link==link{
		r.speech=nil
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
	r := a.audio
	r.syncMu.Lock()
	defer r.syncMu.Unlock()
	fail := func(err error) proto.MusicSourceSyncResultPayload {
		result := r.snapshot
		result.OperationID, result.State, result.Detail = b.OperationID, "failed", err.Error()
		return result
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
	return r.buildAndSwap(ctx, b, true)
}
func musicScriptEnvironment() string {
	if currentPlatform() == proto.Android {
		return "mobile"
	}
	return "desktop"
}

func (r *audioRuntime) buildAndSwap(ctx context.Context, b proto.MusicSourceSyncPayload, persist bool) proto.MusicSourceSyncResultPayload {
	b.ProxyURL, b.AllowedHosts = "", nil
	registry, loaded := musicsource.Build(ctx, b.Sources, musicScriptEnvironment(), musicsource.NetworkFromEnvironment())
	fail := func(err error) proto.MusicSourceSyncResultPayload {
		registry.Close()
		result := r.snapshot
		result.OperationID, result.State, result.Detail = b.OperationID, "failed", err.Error()
		return result
	}
	if ctx.Err() != nil {
		return fail(ctx.Err())
	}
	count := 0
	for _, item := range loaded {
		if item.State == "loaded" {
			count++
		}
	}
	stateName := "synced"
	if count < len(loaded) {
		stateName = "partial"
	}
	if count == 0 && len(loaded) > 0 {
		registry.Close()
		return proto.MusicSourceSyncResultPayload{OperationID: b.OperationID, AppliedBundleHash: r.snapshot.AppliedBundleHash, State: "failed", Detail: "没有音源完成初始化", LoadedSources: loaded}
	}
	if persist {
		raw, err := json.Marshal(b)
		if err != nil {
			return fail(err)
		}
		if err := state.WriteFile(filepath.Join(r.dir, "music_sources.json"), raw); err != nil {
			return fail(err)
		}
	}
	r.manager.Swap(registry)
	r.snapshot = proto.MusicSourceSyncResultPayload{OperationID: b.OperationID, AppliedBundleHash: b.BundleHash, State: stateName, Detail: fmt.Sprintf("%d/%d 音源已加载", count, len(loaded)), LoadedSources: loaded, AppliedAt: time.Now().UnixMilli()}
	return r.snapshot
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
