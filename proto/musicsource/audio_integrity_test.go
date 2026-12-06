package musicsource

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
)

func TestAudioIntegrityThresholds(t *testing.T) {
	for _, tt := range []struct {
		name, format   string
		size, duration int64
		tier           int
	}{
		{"75 KB AAC", "aac", 75_000, 240_000, 0},
		{"185 KB MP3", "mp3", 185_000, 240_000, 0},
		{"480 KB MP3", "mp3", 480_000, 240_000, 0},
		{"960 KB MP3", "mp3", 960_000, 240_000, 0},
		{"1.58 MB M4A", "m4a", 1_580_000, 240_000, 0},
		{"30-second FLAC preview", "flac", 4_000_000, 240_000, 0},
		{"30-second complete track", "mp3", 500_000, 30_000, tierStandard},
		{"320k complete MP3", "mp3", 9_600_000, 240_000, tierHigh},
		{"high bitrate AAC", "aac", 4_500_000, 240_000, tierHigh},
		{"standard Ogg", "ogg", 3_900_000, 240_000, tierStandard},
		{"complete WAV", "wav", 16_000_000, 240_000, tierLossless},
		{"FLAC with unknown duration", "flac", 4 << 20, 0, tierLossless},
		{"unknown duration below minimum", "mp3", 900_000, 0, 0},
	} {
		t.Run(tt.name, func(t *testing.T) {
			got, err := ValidateAudioSize(tt.format, tt.size, tt.duration)
			if tt.tier == 0 && !errors.Is(err, errTrialAudio) ||
				tt.tier != 0 && (err != nil || got.EffectiveTier != tt.tier || got.IsLossless != (tt.tier == tierLossless)) {
				t.Fatalf("check = %+v, error = %v, want tier %d", got, err, tt.tier)
			}
		})
	}
}

func TestResolveSkipsTrialAudio(t *testing.T) {
	var previewRequests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		switch req.URL.Path {
		case "/RS02demo.mp3":
			previewRequests.Add(1)
			t.Error("preview URL was fetched")
		case "/redirect":
			http.Redirect(w, req, "/RS02demo.mp3", http.StatusFound)
		case "/aac":
			serveAudioHeader(w, "aac", 75_000)
		case "/mp3":
			serveAudioHeader(w, "mp3", 185_000)
		case "/m4a":
			serveAudioHeader(w, "m4a", 1_580_000)
		case "/flac":
			serveAudioHeader(w, "flac", 4_000_000)
		default:
			serveAudioHeader(w, "mp3", 10<<20)
		}
	}))
	defer server.Close()
	for _, path := range []string{"/RS02demo.mp3", "/redirect", "/aac", "/mp3", "/m4a", "/flac"} {
		t.Run(path[1:], func(t *testing.T) {
			r := buildTestRegistry(t, Network{AllowedHosts: []string{"127.0.0.1"}},
				testSource("trial", 10, "kw", `["320k","192k","128k"]`, fmt.Sprintf("return %q;", server.URL+path)),
				testSource("full", 20, "kw", `["320k"]`, fmt.Sprintf("return %q;", server.URL+"/full")))
			track, _ := referenceTrack("kw")
			resolved, err := r.Resolve(context.Background(), track, "320k")
			if err != nil {
				t.Fatal(err)
			}
			defer resolved.Audio.Body.Close()
			if resolved.Source != "full" || previewRequests.Load() != 0 {
				t.Fatalf("trial source used: %+v", resolved)
			}
		})
	}
}
