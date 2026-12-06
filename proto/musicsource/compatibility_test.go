package musicsource

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"ghosthand/proto"
)

func TestTrackInfoOmitsEmptyPlatformIDsAndPopulatesMeta(t *testing.T) {
	tests := []struct {
		platform, id, album string
		fields              map[string]any
	}{
		{"wy", "66842", "6548", map[string]any{"id": 66842, "al": map[string]any{"id": 6548}}},
		{"tx", "mid123", "72", map[string]any{"mid": "mid123", "id": 44, "album": map[string]any{"id": 72, "mid": "album123"}}},
		{"kw", "228908", "55", map[string]any{"MUSICRID": "MUSIC_228908", "ALBUMID": "55"}},
		{"mg", "60054701923", "8592", map[string]any{"copyrightId": "60054701923", "songId": "3790007", "albums": []any{map[string]any{"id": "8592"}}}},
	}
	box, err := NewSandbox(context.Background(), `
		lx.on('request', ({info}) => info.musicInfo.hash ?? info.musicInfo.songmid ?? info.musicInfo.id);
		const platform = {actions: ['musicUrl']};
		lx.send('inited', {sources: {wy: platform, tx: platform, kw: platform, mg: platform}});
	`, "desktop", Network{})
	if err != nil {
		t.Fatal(err)
	}
	defer box.Close()
	for _, tt := range tests {
		t.Run(tt.platform, func(t *testing.T) {
			originalMeta := map[string]any{"extension": "preserve", "hash": ""}
			tt.fields["name"], tt.fields["hash"], tt.fields["meta"] = "探活", "", originalMeta
			result := decodeSearch(tt.platform, []any{tt.fields}, 1)
			if len(result.Tracks) != 1 {
				t.Fatalf("tracks = %+v", result.Tracks)
			}
			track := result.Tracks[0]
			meta, _ := track.Info["meta"].(map[string]any)
			if _, exists := track.Info["hash"]; exists || field(track.Info, "albumId") != tt.album ||
				field(meta, "albumId") != tt.album || field(meta, "songmid") != tt.id || meta["extension"] != "preserve" {
				t.Fatalf("unexpected track metadata: %+v", track.Info)
			}
			if _, exists := meta["hash"]; exists || originalMeta["hash"] != "" {
				t.Fatalf("normalization polluted metadata: %+v / %+v", meta, originalMeta)
			}
			var id string
			err := box.Call(context.Background(), tt.platform, "musicUrl", map[string]any{"musicInfo": track.Info}, &id)
			if err != nil || id != tt.id {
				t.Fatalf("nullish lookup = %q, %v; want %q", id, err, tt.id)
			}
		})
	}
	migu, _ := referenceTrack("mg")
	meta, _ := migu.Info["meta"].(map[string]any)
	if field(migu.Info, "albumId") != "8592" || field(meta, "albumId") != "8592" || field(meta, "songId") != "3790007" {
		t.Fatalf("Migu reference fields = %+v", migu.Info)
	}
}

func TestSandboxInitDrainsPendingRequestCallbacks(t *testing.T) {
	var unexpected atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/slow":
			<-r.Context().Done()
		case "/token":
			_, _ = io.WriteString(w, "new-token")
		default:
			unexpected.Add(1)
			http.Error(w, "drain issued a network request", http.StatusBadRequest)
		}
	}))
	defer server.Close()
	script := fmt.Sprintf(`
		const base = %q;
		let tokenPromise = null;
		const request = path => new Promise((resolve, reject) => {
			lx.request(base + path, (error, res, body) => error ? reject(error) : resolve(body));
		});
		function refresh(path, fallback) {
			tokenPromise = request(path).catch(error => {
				if (fallback) return request(fallback);
				throw error;
			}).finally(() => { tokenPromise = null; });
			return tokenPromise;
		}
		refresh('/slow', '/drain-must-not-fetch').catch(() => {});
		lx.on('request', async ({info}) => {
			if (info?.simulateTimeout) return await refresh('/slow', '/drain-must-not-fetch');
			return base + '/' + await (tokenPromise ?? refresh('/token'));
		});
		lx.send('inited', {sources: {kg: {actions: ['musicUrl']}}});
	`, server.URL)
	ctx, cancel := context.WithTimeout(context.Background(), 4*time.Second)
	defer cancel()
	box, err := NewSandbox(ctx, script, "desktop", Network{AllowedHosts: []string{"127.0.0.1"}})
	if err != nil {
		t.Fatal(err)
	}
	defer box.Close()
	var got string
	if err := box.Call(ctx, "kg", "musicUrl", nil, &got); err != nil || got != server.URL+"/new-token" {
		t.Fatalf("call after draining initialization: %q, %v", got, err)
	}
	short, stop := context.WithTimeout(ctx, 100*time.Millisecond)
	defer stop()
	if err := box.Call(short, "kg", "musicUrl", map[string]bool{"simulateTimeout": true}, &got); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected timed-out call, got %v", err)
	}
	if err := box.Call(ctx, "kg", "musicUrl", nil, &got); err != nil || got != server.URL+"/new-token" {
		t.Fatalf("call after draining timed-out request: %q, %v", got, err)
	}
	if unexpected.Load() != 0 || box.jobs != nil || box.requests != nil || box.draining {
		t.Fatal("request cleanup retained work or issued a network request")
	}
}

func TestSandboxConsoleAndUnknownLxOnEvents(t *testing.T) {
	box, err := NewSandbox(context.Background(), `
		console.group('init');
		console.groupCollapsed('config');
		console.table([{ok: true}]);
		console.time('init');
		console.count('init');
		console.assert(false, 'assert is advisory');
		lx.on(lx.EVENT_NAMES.showConfigView, () => { throw new Error('unsupported event invoked') });
		console.timeLog('init');
		console.timeEnd('init');
		console.countReset('init');
		console.groupEnd();
		console.clear();
		lx.on('request', () => 'https://example.com/audio');
		lx.on('other', () => 'wrong handler');
		lx.send('inited', {sources: {kw: {actions: ['musicUrl']}}});
	`, "desktop", Network{})
	if err != nil {
		t.Fatal(err)
	}
	defer box.Close()
	var result string
	if err := box.Call(context.Background(), "kw", "musicUrl", nil, &result); err != nil || result != "https://example.com/audio" {
		t.Fatalf("request handler = %q, %v", result, err)
	}
	logs := strings.Join(box.Logs(), "\n")
	if !strings.Contains(logs, "table:") || !strings.Contains(logs, "ignored unsupported event") {
		t.Fatalf("unexpected console: %s", logs)
	}
}

func TestValidatorRateLimitBackoffAndSkippedPlatforms(t *testing.T) {
	audio := append([]byte("ID3"), bytes.Repeat([]byte{1}, 10<<20)...)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "audio/mpeg")
		http.ServeContent(w, r, "probe.mp3", time.Time{}, bytes.NewReader(audio))
	}))
	defer server.Close()
	network := Network{
		AllowedHosts: []string{"127.0.0.1"},
		catalogTransport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
			if r.URL.Hostname() == "search.kuwo.cn" && r.URL.Query().Get("all") == referenceProbeQuery {
				return catalogResponse(http.StatusOK, `{"abslist":[{"MUSICRID":"MUSIC_228908","SONGNAME":"晴天","ALBUMID":"321"}]}`), nil
			}
			if r.URL.Hostname() == "music.163.com" && r.URL.Query().Get("s") == "陈奕迅 十年" {
				return catalogResponse(http.StatusOK, `{"result":{"songs":[{"id":66842,"name":"十年"}]}}`), nil
			}
			return nil, fmt.Errorf("unexpected catalog request: %s", r.URL)
		}),
	}
	script := fmt.Sprintf(`
		const now = Date.now();
		let requests = [now, now, now, now], accepted = 0;
		const caps = {actions: ['musicUrl'], qualitys: ['320k']};
		lx.on('request', async ({source, info}) => {
			console.log('probe-' + source);
			const now = Date.now();
			requests = requests.filter(previous => now - previous < 2000);
			if (requests.length >= 4) throw new Error('请求过速：2秒内仅允许4次');
			if (accepted && now - accepted < 600) throw new Error('missing pacing');
			requests.push(now);
			accepted = now;
			if (source === 'kw' && info.musicInfo.meta.albumId !== '321') throw new Error('albumId missing');
			return %q;
		});
		lx.send('inited', {sources: {local: caps, qs: caps, kw: caps, wy: caps}});
	`, server.URL)
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	report := (Validator{Network: network}).Verify(ctx, script, nil, false)
	if report.Status != "verified" || !strings.Contains(report.Summary, "2/2 平台可用") || !report.Platforms["kw"].RateLimited {
		t.Fatalf("verification = %+v", report)
	}
	logs := strings.Join(report.Logs, "\n")
	if !strings.Contains(logs, "[kw] log: probe-kw") || !strings.Contains(logs, "[wy] log: probe-wy") {
		t.Fatalf("missing per-platform log prefix: %s", logs)
	}
	for _, platform := range []string{"local", "qs"} {
		if !report.Platforms[platform].Skipped || report.Platforms[platform].Error != "" {
			t.Errorf("%s must be skipped: %+v", platform, report.Platforms[platform])
		}
	}
}

func TestCheckScriptAllowsUpTo1MiB(t *testing.T) {
	for _, size := range []int{650 << 10, proto.MaxMusicScript, proto.MaxMusicScript + 1} {
		script := "/*" + strings.Repeat("x", size-4) + "*/"
		if err := CheckScript(script); (err != nil) != (size > proto.MaxMusicScript) {
			t.Errorf("CheckScript(%d bytes) = %v", size, err)
		}
	}
}

func TestCatalogRetriesReadFailureOnce(t *testing.T) {
	for _, failure := range []error{io.EOF, errors.New("read: connection reset by peer")} {
		t.Run(failure.Error(), func(t *testing.T) {
			var calls int
			network := Network{catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
				calls++
				if req.Method != http.MethodGet {
					t.Errorf("retried a non-GET catalog request: %s", req.Method)
				}
				if calls == 1 {
					return nil, failure
				}
				return catalogResponse(http.StatusOK, kugouProbeResult), nil
			})}
			result, err := network.Search(context.Background(), "kg", referenceProbeQuery, 1, 10)
			if err != nil || calls != 2 || !slices.ContainsFunc(result.Tracks, func(track Track) bool { return track.Title == "晴天" }) {
				t.Fatalf("catalog retry: %d calls, %+v, %v", calls, result, err)
			}
		})
	}
}

func TestSandboxRequestNilBodyHeadersAndBOM(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("X-Unset") != "" {
			t.Errorf("unset header was sent: %v", r.Header)
		}
		_, _ = io.WriteString(w, "\xef\xbb\xbf{\"ok\":true}")
	}))
	defer server.Close()
	req, err := buildRequest(server.URL, map[string]any{"headers": map[string]any{"X-Unset": nil}})
	if err != nil || req.Body != nil {
		t.Fatalf("GET without body: %+v, %v", req, err)
	}
	box := Sandbox{network: Network{AllowedHosts: []string{"127.0.0.1"}}}
	result, raw, err := box.doRequest(req, 0)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := result["body"].(map[string]any)
	if body["ok"] != true || !bytes.HasPrefix(raw, []byte("\xef\xbb\xbf")) {
		t.Fatalf("JSON result = %+v, raw = %q", result, raw)
	}
}
