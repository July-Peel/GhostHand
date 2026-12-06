package musicsource

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
)

func TestResolveSoundQualityAcrossSources(t *testing.T) {
	for _, tt := range []struct {
		name, fallbackFormat string
		fallbackBytes        int
	}{
		{"standard MP3 cannot beat FLAC", "mp3", 4 << 20},
		{"M4A is not FLAC", "m4a", 3_200_000},
		{"Ogg is not FLAC", "ogg", 3_200_000},
	} {
		t.Run(tt.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
				if req.URL.Path == "/lossless" {
					serveAudioHeader(w, "flac", 25<<20)
				} else {
					serveAudioHeader(w, tt.fallbackFormat, tt.fallbackBytes)
				}
			}))
			defer server.Close()
			r := buildTestRegistry(t, Network{AllowedHosts: []string{"127.0.0.1"}},
				testSource("first", 10, "kw", `["flac","320k","128k"]`, fmt.Sprintf("return %q;", server.URL+"/fallback")),
				testSource("second", 20, "kw", `["flac"]`, fmt.Sprintf("return %q;", server.URL+"/lossless")))
			track, _ := referenceTrack("kw")
			result, err := r.Resolve(context.Background(), track, "")
			if err != nil {
				t.Fatal(err)
			}
			defer result.Audio.Body.Close()
			if result.Source != "second" || result.Quality != "flac" || result.Audio.Format != "flac" {
				t.Fatalf("unexpected resolution: %+v", result)
			}
		})
	}
}

func TestResolveReusesDowngradeURL(t *testing.T) {
	var requests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		requests.Add(1)
		serveAudioHeader(w, "mp3", 10<<20)
	}))
	defer server.Close()
	r := buildTestRegistry(t, Network{AllowedHosts: []string{"127.0.0.1"}},
		testSource("first", 10, "kw", `["flac","320k"]`, fmt.Sprintf("if (info.type === 'flac') return %q;", server.URL)),
		testSource("second", 20, "kw", `["flac","320k"]`, "return undefined;"))
	track, _ := referenceTrack("kw")
	result, err := r.Resolve(context.Background(), track, "flac")
	if err != nil {
		t.Fatal(err)
	}
	defer result.Audio.Body.Close()
	logs := strings.Join(r.entries[0].sandbox.Logs(), "\n")
	if result.Source != "first" || result.Quality != "320k" || strings.Count(logs, "musicUrl:") != 1 || requests.Load() != 2 {
		t.Fatalf("downgrade used another script call: %+v, script: %s, HTTP requests: %d", result, logs, requests.Load())
	}
}

func TestResolveUsesCoolingOnlyIfHealthyTiersFail(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.URL.Path == "/lossless" {
			serveAudioHeader(w, "flac", 25<<20)
		} else {
			serveAudioHeader(w, "mp3", 4<<20)
		}
	}))
	defer server.Close()
	coolingLossless := testSource("cooling", 10, "kw", `["flac"]`, fmt.Sprintf("return %q;", server.URL+"/lossless"))
	coolingLossless.FailedPlatforms = []string{"kw"}
	r := buildTestRegistry(t, Network{AllowedHosts: []string{"127.0.0.1"}}, coolingLossless,
		testSource("standard", 20, "kw", `["128k"]`, fmt.Sprintf("return %q;", server.URL+"/standard")))
	track, _ := referenceTrack("kw")
	first, err := r.Resolve(context.Background(), track, "flac")
	if err != nil {
		t.Fatal(err)
	}
	first.Audio.Body.Close()
	if first.Source != "standard" || first.Quality != "128k" {
		t.Fatalf("healthy standard stream should precede cooling source: %+v", first)
	}
	second, err := r.Resolve(context.Background(), track, "flac", first.Choice)
	if err != nil {
		t.Fatal(err)
	}
	defer second.Audio.Body.Close()
	if second.Source != "cooling" || second.Quality != "flac" {
		t.Fatalf("cooling fallback not used: %+v", second)
	}
}

func TestResolveAcceptsCompleteAudioOn128kRequest(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.URL.Path == "/320k" {
			serveAudioHeader(w, "mp3", 10<<20)
		} else {
			serveAudioHeader(w, "mp3", 3<<20)
		}
	}))
	defer server.Close()
	for _, tt := range []struct {
		name, path, wantQuality string
		durationMS              int64
	}{
		{"unknown duration 3MB 128k MP3", "/128k", "128k", 0},
		{"upstream returns 320k for 128k request", "/320k", "320k", 240_000},
	} {
		t.Run(tt.name, func(t *testing.T) {
			r := buildTestRegistry(t, Network{AllowedHosts: []string{"127.0.0.1"}},
				testSource("only", 10, "kw", `["128k"]`, fmt.Sprintf("return %q;", server.URL+tt.path)))
			track, _ := NewTrack("kw", map[string]any{"rid": "123", "name": "晴天", "singer": "周杰伦", "duration_ms": tt.durationMS})
			result, err := r.Resolve(context.Background(), track, "128k")
			if err != nil {
				t.Fatal(err)
			}
			defer result.Audio.Body.Close()
			if result.Quality != tt.wantQuality {
				t.Fatalf("got quality %q, want %q", result.Quality, tt.wantQuality)
			}
		})
	}
}

func TestResolveLosslessTriesSecondMatchingAlternateTrack(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		serveAudioHeader(w, "flac", 25<<20)
	}))
	defer server.Close()
	r := buildTestRegistry(t, Network{
		AllowedHosts: []string{"127.0.0.1"},
		catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
			if req.URL.Hostname() == "search.kuwo.cn" {
				return catalogResponse(http.StatusOK, `{"abslist":[
					{"MUSICRID":"MUSIC_vip","SONGNAME":"晴天","ARTIST":"周杰伦","DURATION":"269"},
					{"MUSICRID":"MUSIC_free","SONGNAME":"晴天","ARTIST":"周杰伦","DURATION":"269"}
				]}`), nil
			}
			return catalogResponse(http.StatusOK, "{}"), nil
		}),
	}, testSource("kw-flac", 10, "kw", `["flac"]`, fmt.Sprintf(`
		if (info.musicInfo.rid === 'vip') throw new Error('歌曲需要VIP');
		if (info.musicInfo.rid === 'free') return %q;
	`, server.URL)))
	track, _ := referenceTrack("tx")
	result, err := r.Resolve(context.Background(), track, "flac")
	if err != nil {
		t.Fatal(err)
	}
	defer result.Audio.Body.Close()
	if result.Track.ID != "trk_kw_free" || result.Quality != "flac" {
		t.Fatalf("expected second matching alternate FLAC, got %+v", result)
	}
}
