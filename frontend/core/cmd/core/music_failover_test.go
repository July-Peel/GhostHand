package main

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"sync/atomic"
	"testing"
	"time"

	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

func testMusicRuntime(t *testing.T, items ...proto.MusicSourceItem) (*agent, *musicsource.Registry, context.Context) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	dir := t.TempDir()
	r := &audioRuntime{ctx: ctx, dir: dir, loadGate: make(chan struct{}, 1), tracks: make(map[string]cachedTrack)}
	t.Cleanup(func() {
		cancel()
		r.closeMusicSources()
	})
	registry, statuses := musicsource.Build(ctx, items, "desktop", musicsource.Network{AllowedHosts: []string{"127.0.0.1"}})
	r.manager.Swap(registry)
	r.loaded.Store(true)
	for _, status := range statuses {
		if status.State != "loaded" {
			t.Fatalf("fixture source did not load: %+v", status)
		}
	}
	return &agent{audio: r}, registry, ctx
}

func fixtureMusicSource(name string, priority int, behavior string) proto.MusicSourceItem {
	return proto.MusicSourceItem{ID: name, Name: name, Priority: priority, Script: fmt.Sprintf(`
		lx.on('request', ({info}) => { %s });
		lx.send('inited', {sources: {fixture: {actions: ['musicUrl'], qualitys: ['128k']}}});
	`, behavior)}
}

func fixtureMusicTrack(id string) musicsource.Track {
	track, _ := musicsource.NewTrack("fixture", map[string]any{"id": id, "name": "原版歌曲", "singer": "歌手", "duration_ms": 240_000})
	return track
}

func TestDownloadMusicDiscardsChunkedTrial(t *testing.T) {
	var trials, full atomic.Int32
	preview := append([]byte("ID3"), bytes.Repeat([]byte{1}, (185<<10)-3)...)
	complete := append([]byte("ID3"), bytes.Repeat([]byte{2}, (4<<20)-3)...)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		w.Header().Set("Content-Type", "audio/mpeg")
		if req.URL.Path == "/trial" {
			trials.Add(1)
			w.(http.Flusher).Flush()
			_, _ = w.Write(preview)
			return
		}
		full.Add(1)
		http.ServeContent(w, req, "complete.mp3", time.Time{}, bytes.NewReader(complete))
	}))
	defer server.Close()
	a, registry, ctx := testMusicRuntime(t,
		fixtureMusicSource("trial", 10, fmt.Sprintf("return %q;", server.URL+"/trial")),
		fixtureMusicSource("complete", 20, fmt.Sprintf("return %q;", server.URL+"/full")))
	track := fixtureMusicTrack("download")
	a.audio.remember(registry, []musicsource.Track{track})
	dir := t.TempDir()
	value, err := a.downloadMusic(ctx, proto.AudioArgs{TrackID: track.ID, Quality: "128k", SaveDir: dir})
	if err != nil {
		t.Fatal(err)
	}
	result := value.(map[string]any)
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != 1 || result["resolved_by_source"] != "complete" || result["size_bytes"] != int64(len(complete)) ||
		result["version_tag"] != "original" || trials.Load() != 1 || full.Load() != 1 {
		t.Fatalf("download result=%+v, files=%v, error=%v, trial requests=%d, full requests=%d", result, entries, err, trials.Load(), full.Load())
	}
	content, err := os.ReadFile(result["file_path"].(string))
	if err != nil || !bytes.Equal(content, complete) {
		t.Fatalf("download contains %d bytes, error %v", len(content), err)
	}
}

func TestStageMusicPlaybackTriesNextCandidate(t *testing.T) {
	complete := append([]byte("ID3"), bytes.Repeat([]byte{2}, (4<<20)-3)...)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		// Force unknown-length transfer through the same stage used by the player.
		w.(http.Flusher).Flush()
		_, _ = w.Write(complete)
	}))
	defer server.Close()
	a, registry, ctx := testMusicRuntime(t, fixtureMusicSource("complete", 10,
		fmt.Sprintf("if (info.musicInfo.id === 'second') return %q;", server.URL)))
	proxy, err := newAudioProxy(ctx, a.audio.dir)
	if err != nil {
		t.Fatal(err)
	}
	a.audio.proxy = proxy
	first, second := fixtureMusicTrack("first"), fixtureMusicTrack("second")
	selection := musicSelection{candidates: []musicsource.Track{first, second}}
	resolved, stream, address, _, err := a.stageMusicPlayback(ctx, registry, proto.AudioArgs{Quality: "128k"}, &selection)
	if err != nil {
		t.Fatal(err)
	}
	defer proxy.release(stream, false)
	if resolved.Track.ID != second.ID || resolved.Audio.Size != int64(len(complete)) || resolved.BitrateKbps == 0 {
		t.Fatalf("playback did not advance to the second candidate: %+v", resolved)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, address, nil)
	if err != nil {
		t.Fatal(err)
	}
	response, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	content, err := io.ReadAll(response.Body)
	if err != nil || response.StatusCode != 200 || !bytes.Equal(content, complete) {
		t.Fatalf("staged playback: status=%d, size=%d, error=%v", response.StatusCode, len(content), err)
	}
}
