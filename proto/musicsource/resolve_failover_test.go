package musicsource

import (
	"bytes"
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"

	"ghosthand/proto"
)

func testSource(name string, priority int, platform, aliases, handler string) proto.MusicSourceItem {
	return proto.MusicSourceItem{ID: name, Name: name, Priority: priority, Script: fmt.Sprintf(`
		lx.on('request', async ({action, info}) => {
			console.log(action + ':' + info.type);
			%s
		});
		lx.send('inited', {sources: {%s: {actions: ['musicUrl'], qualitys: %s}}});
	`, handler, platform, aliases)}
}

func serveAudioHeader(w http.ResponseWriter, format string, size int) {
	magic := map[string][]byte{
		"mp3": []byte("ID3"), "flac": []byte("fLaC"), "ogg": []byte("OggS"),
		"m4a": []byte("\x00\x00\x00\x18ftypM4A "), "aac": {0xff, 0xf1},
	}[format]
	w.Header().Set("Content-Length", strconv.Itoa(size))
	prefix := bytes.Repeat([]byte{0x11}, min(size, 64<<10))
	copy(prefix, magic)
	_, _ = w.Write(prefix)
}

func TestResolveBreaksBeforeRetryingBadSources(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.URL.Path == "/502" {
			w.WriteHeader(http.StatusBadGateway)
			return
		}
		serveAudioHeader(w, "mp3", 10<<20)
	}))
	defer server.Close()
	for _, tt := range []struct {
		name, behavior string
		calls          int
	}{
		{"deadline", "while (true) {}", 1},
		{"limit", "throw new Error('请求过速：2秒内仅允许4次');", 1},
		{"upstream HTTP 502", fmt.Sprintf("return %q;", server.URL+"/502"), 1},
		{"repeated business failure", "throw new Error('所有音源均失败');", 2},
		{"empty results", "return undefined;", 2},
	} {
		t.Run(tt.name, func(t *testing.T) {
			r := buildTestRegistry(t, Network{AllowedHosts: []string{"127.0.0.1"}},
				testSource("first", 10, "kw", `["flac","320k","192k","128k"]`, tt.behavior),
				testSource("second", 20, "kw", `["320k"]`, fmt.Sprintf("return %q;", server.URL+"/full")))
			track, _ := referenceTrack("kw")
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			result, err := r.Resolve(ctx, track, "flac")
			if err != nil {
				t.Fatal(err)
			}
			result.Audio.Body.Close()
			if result.Source != "second" || result.Quality != "320k" {
				t.Fatalf("unexpected stream: %+v", result)
			}
			first := r.entries[0].sandbox
			if got := strings.Count(strings.Join(first.Logs(), "\n"), "musicUrl:"); got != tt.calls {
				t.Fatalf("first source attempted %d times, want %d", got, tt.calls)
			}
			if rankPlatform(r.healthSnapshot(), sourcePlatform{first, "kw"}, time.Now()) != cooling {
				t.Fatal("the failing source was not cooled")
			}
		})
	}
}

func TestResolveUsesSourceCatalogAfterBuiltInFailure(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		serveAudioHeader(w, "mp3", 10<<20)
	}))
	defer server.Close()
	source := proto.MusicSourceItem{ID: "tx-only", Script: fmt.Sprintf(`
		lx.on('request', ({action, info}) => {
			if (action === 'musicSearch') {
				return [{mid: 'matched', name: '晴天', singer: '周杰倫', duration: 269}];
			}
			if (info.musicInfo.mid === 'matched') return %q;
		});
		lx.send('inited', {sources: {tx: {actions: ['musicUrl', 'musicSearch'], qualitys: ['320k']}}});
	`, server.URL)}
	r := buildTestRegistry(t, Network{
		AllowedHosts: []string{"127.0.0.1"},
		catalogTransport: roundTripFunc(func(*http.Request) (*http.Response, error) {
			return catalogResponse(http.StatusBadGateway, ""), nil
		}),
	}, source)
	track, _ := referenceTrack("kw")
	result, err := r.Resolve(context.Background(), track, "320k")
	if err != nil {
		t.Fatal(err)
	}
	defer result.Audio.Body.Close()
	if result.Track.ID != "trk_tx_matched" {
		t.Fatalf("unexpected alternate: %+v", result.Track)
	}
}
