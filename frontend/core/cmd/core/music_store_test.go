package main

import (
	"context"
	"testing"

	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

func TestSyncMusicRemovesSourcesAndCachedTracks(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	runtime := &audioRuntime{ctx: ctx, dir: t.TempDir(), loadGate: make(chan struct{}, 1), tracks: make(map[string]cachedTrack)}
	defer runtime.closeMusicSources()
	a := &agent{audio: runtime}
	makeSource := func(id string) proto.MusicSourceItem {
		script := `lx.on('request', () => 'https://example.com/song');
			lx.send('inited', {sources: {kw: {actions: ['musicUrl'], qualitys: ['128k']}}});` + "\n// " + id
		return proto.MusicSourceItem{ID: id, Name: id, Script: script, SHA256: proto.SHA256([]byte(script))}
	}
	first, second := makeSource("first"), makeSource("second")
	apply := func(id string, sources []proto.MusicSourceItem) proto.MusicSourceSyncResultPayload {
		t.Helper()
		result := a.syncMusic(ctx, proto.MusicSourceSyncPayload{OperationID: id, BundleHash: proto.MusicBundleHash(sources), Sources: sources})
		if result.State != "synced" {
			t.Fatalf("sync %s: %+v", id, result)
		}
		return result
	}
	apply("initial", []proto.MusicSourceItem{first, second})
	oldRegistry, release := runtime.manager.Acquire()
	defer release()
	tracks := []musicsource.Track{{ID: "old-track"}}
	runtime.remember(oldRegistry, tracks)
	if len(runtime.tracks) != 1 {
		t.Fatal("track was not cached before removal")
	}
	apply("remove", []proto.MusicSourceItem{second})
	runtime.remember(oldRegistry, tracks)
	release()
	bundle, err := runtime.readMusicBundle()
	if err != nil || len(bundle.Sources) != 1 || bundle.Sources[0].ID != second.ID || bundle.Sources[0].Script != second.Script ||
		runtime.manager.Loaded() != 1 || len(runtime.tracks) != 0 {
		t.Fatalf("after removal: sources=%d active=%d tracks=%d, err=%v", len(bundle.Sources), runtime.manager.Loaded(), len(runtime.tracks), err)
	}

	result := apply("clear", []proto.MusicSourceItem{})
	bundle, err = runtime.readMusicBundle()
	if err != nil || len(bundle.Sources) != 0 || bundle.BundleHash != "" || result.AppliedBundleHash != "" ||
		result.Detail != "0/0 音源已加载" || runtime.manager.Loaded() != 0 {
		t.Fatalf("after clear: %+v (stored sources=%d hash=%q), err=%v", result, len(bundle.Sources), bundle.BundleHash, err)
	}
}
