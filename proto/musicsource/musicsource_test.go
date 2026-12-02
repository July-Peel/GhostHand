package musicsource

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"ghosthand/proto"
)

func TestParseMetadataAndQualityFallback(t *testing.T) {
	script := "\ufeff// leading comment\n'use strict';\n/*!\n * @name 测试音源\n * @description 聚合描述\n * @version 1.2.3\n * @author Tester\n * @homepage https://example.com\n * @repository https://example.com/repo\n * @updateUrl https://example.com/update.js\n */\n"
	meta := ParseMetadata(script)
	if meta.Name != "测试音源" || meta.Version != "1.2.3" || meta.Author != "Tester" || meta.UpdateURL != "https://example.com/update.js" {
		t.Fatalf("unexpected metadata: %+v", meta)
	}

	got := QualityFallback("hires", []string{"128k", "320k", "flac", "flac24bit"})
	want := []string{"flac24bit", "flac", "320k", "128k"}
	if strings.Join(got, ",") != strings.Join(want, ",") {
		t.Fatalf("QualityFallback(hires) = %v, want %v", got, want)
	}
	if def := QualityFallback("unknown", []string{"128k", "hq"}); len(def) != 2 || def[0] != "hq" || def[1] != "128k" {
		t.Fatalf("QualityFallback(unknown) = %v, want [hq 128k]", def)
	}
}

func TestReferenceTrackAndMatcher(t *testing.T) {
	for _, platform := range Platforms {
		track, ok := referenceTrack(platform)
		if !ok {
			t.Fatalf("missing reference track for %s", platform)
		}
		if track.DurationMS != 269000 || track.Interval != "04:29" {
			t.Fatalf("referenceTrack(%s) duration=%d interval=%q, want 269000 / 04:29", platform, track.DurationMS, track.Interval)
		}
	}
	a := Track{Title: "晴天 (Live)", Artist: "周杰伦 / 费玉清", DurationMS: 269000}
	b := Track{Title: "晴天（Live）", Artist: "费玉清、周杰伦", DurationMS: 271000}
	if !Matches(a, b) {
		t.Fatalf("expected tracks to match: %+v vs %+v", a, b)
	}
	c := Track{Title: "晴天", Artist: "周杰伦", DurationMS: 200000}
	if Matches(a, c) {
		t.Fatalf("expected duration/artist mismatch not to match")
	}
}

func TestSandboxPolyfillsRequestAndGuardrails(t *testing.T) {
	var seenBody []byte
	var seenCT string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seenCT = r.Header.Get("Content-Type")
		seenBody, _ = io.ReadAll(r.Body)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"ok":true,"url":"` + "http://" + r.Host + `/audio.mp3"}`))
	}))
	defer srv.Close()

	u, _ := url.Parse(srv.URL)
	netCfg := Network{AllowedHosts: []string{u.Hostname()}}

	script := fmt.Sprintf(`
		const { EVENT_NAMES, on, send, request, utils } = globalThis.lx;
		const parsed = new URL("%s/echo?a=1&b=2");
		if (parsed.searchParams.get("a") !== "1") throw new Error("URLSearchParams broken");
		const enc = utils.crypto.md5("ghosthand");
		if (enc.length !== 32) throw new Error("md5 broken");
		const b = Buffer.from("hello", "utf8");
		if (b.toString("hex") !== "68656c6c6f") throw new Error("Buffer broken");

		on(EVENT_NAMES.request, async ({ source, action, info }) => {
			const winner = await Promise.any([Promise.reject(new Error("fail")), Promise.resolve("ok")]);
			if (winner !== "ok") throw new Error("Promise.any broken");
			const zipped = await utils.zlib.deflate("ping");
			const unzipped = await utils.zlib.inflate(zipped);
			if (utils.buffer.bufToString(unzipped, "utf8") !== "ping") throw new Error("zlib broken");
			return await new Promise((resolve, reject) => {
				request("%s/echo", { method: "POST", timeout: 2500.5, body: Buffer.from([1, 2, 3, 4]) }, (err, resp, body) => {
					if (err) return reject(err);
					if (typeof resp.raw.toString !== "function" || resp.raw.toString("utf8").indexOf('"ok":true') < 0) {
						return reject(new Error("resp.raw is not Buffer-compatible: " + resp.raw.toString("utf8")));
					}
					resolve(body.url);
				});
			});
		});
		send(EVENT_NAMES.inited, {
			sources: {
				wy: { type: "music", actions: ["musicUrl"], qualitys: ["128k", "320k", "flac"] }
			}
		});
	`, srv.URL, srv.URL)

	ctx := context.Background()
	box, err := NewSandbox(ctx, script, "desktop", netCfg)
	if err != nil {
		t.Fatalf("NewSandbox failed: %v", err)
	}
	defer box.Close()

	var res string
	if err := box.Call(ctx, "wy", "musicUrl", map[string]any{"type": "320k", "musicInfo": map[string]any{"id": "186016"}}, &res); err != nil {
		t.Fatalf("box.Call failed: %v", err)
	}
	if !strings.HasSuffix(res, "/audio.mp3") {
		t.Fatalf("unexpected musicUrl result: %#v", res)
	}
	if !bytes.Equal(seenBody, []byte{1, 2, 3, 4}) {
		t.Fatalf("binary Buffer body corrupted: got %x (ct=%q), want 01020304", seenBody, seenCT)
	}

	// SSRF check: without AllowedHosts, 127.0.0.1 must be blocked.
	blockedBox, err := NewSandbox(ctx, script, "desktop", Network{})
	if err != nil {
		t.Fatalf("NewSandbox (blocked) failed: %v", err)
	}
	defer blockedBox.Close()
	var blockedRes string
	if err := blockedBox.Call(ctx, "wy", "musicUrl", map[string]any{"type": "320k", "musicInfo": map[string]any{"id": "186016"}}, &blockedRes); err == nil {
		t.Fatalf("expected SSRF request to loopback to be blocked")
	}
}

func TestSandboxUpdateAlertNullSafetyAndTimeout(t *testing.T) {
	// updateAlert with active setInterval should return immediately instead of waiting 10s.
	alertScript := `
		setInterval(() => {}, 5000);
		lx.send('updateAlert', { log: 'please upgrade', updateUrl: 'https://example.com/v2.js' });
	`
	start := time.Now()
	box, err := NewSandbox(context.Background(), alertScript, "desktop", Network{})
	if err != nil {
		t.Fatalf("updateAlert sandbox failed: %v", err)
	}
	defer box.Close()
	if time.Since(start) > 2*time.Second {
		t.Fatalf("updateAlert with setInterval took too long: %v", time.Since(start))
	}
	if box.alert == nil || box.alert.Log != "please upgrade" {
		t.Fatalf("unexpected updateAlert: %+v", box.alert)
	}

	// Null safety in lx.send('inited', null) must return error without panicking.
	nullScript := `lx.send('inited', null);`
	if _, err := NewSandbox(context.Background(), nullScript, "desktop", Network{}); err == nil {
		t.Fatalf("expected error for lx.send('inited', null)")
	}

	// Infinite loop must be interrupted by context timeout.
	loopCtx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer cancel()
	if _, err := NewSandbox(loopCtx, `while(true){}`, "desktop", Network{}); err == nil {
		t.Fatalf("expected timeout error for infinite loop")
	}
}

func TestValidatorAndOpenAudioChecks(t *testing.T) {
	mp3Payload := append([]byte("ID3\x03\x00\x00\x00\x00\x00\x00"), bytes.Repeat([]byte{0x55}, 40000)...)
	flacPayload := append([]byte("fLaC"), bytes.Repeat([]byte{0x11}, 50000)...)
	kuwoFake := append([]byte("ID3\x03\x00\x00\x00\x00\x00\x00"), bytes.Repeat([]byte{0x22}, 181521-10)...)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ok.mp3":
			w.Header().Set("Content-Type", "audio/mpeg")
			http.ServeContent(w, r, "ok.mp3", time.Time{}, bytes.NewReader(mp3Payload))
		case "/ok.flac":
			w.Header().Set("Content-Type", "audio/flac")
			http.ServeContent(w, r, "ok.flac", time.Time{}, bytes.NewReader(flacPayload))
		case "/kuwo-fake.mp3":
			w.Header().Set("Content-Type", "audio/mpeg")
			http.ServeContent(w, r, "kuwo-fake.mp3", time.Time{}, bytes.NewReader(kuwoFake))
		case "/nf/resource/ad.mp3":
			w.Header().Set("Content-Type", "audio/mpeg")
			http.ServeContent(w, r, "ad.mp3", time.Time{}, bytes.NewReader(mp3Payload))
		case "/html":
			w.Header().Set("Content-Type", "text/html")
			http.ServeContent(w, r, "err.html", time.Time{}, bytes.NewReader(bytes.Repeat([]byte("<html>err</html>"), 4000)))
		case "/bad-magic":
			w.Header().Set("Content-Type", "application/octet-stream")
			http.ServeContent(w, r, "bad.bin", time.Time{}, bytes.NewReader(bytes.Repeat([]byte("XXXX"), 12000)))
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	u, _ := url.Parse(srv.URL)
	netCfg := Network{AllowedHosts: []string{u.Hostname()}}

	// Verify 5-point fake-audio checks directly.
	if a, err := netCfg.OpenAudio(context.Background(), srv.URL+"/ok.mp3", "wy", true); err != nil || a.Format != "mp3" {
		t.Fatalf("OpenAudio(ok.mp3) = %+v, err=%v", a, err)
	} else {
		a.Body.Close()
	}
	for _, bad := range []string{"/kuwo-fake.mp3", "/nf/resource/ad.mp3", "/html", "/bad-magic", "/missing"} {
		if a, err := netCfg.OpenAudio(context.Background(), srv.URL+bad, "kw", true); err == nil {
			a.Body.Close()
			t.Fatalf("expected OpenAudio(%s) to fail", bad)
		}
	}

	// Verify 3-stage Validator with hires failing -> flac succeeding fallback!
	script := fmt.Sprintf(`
		lx.on('request', async ({ source, action, info }) => {
			if (source === 'wy') {
				if (info.type === 'hires') return "%s/missing";
				if (info.type === 'flac') return "%s/ok.flac";
				return "%s/ok.mp3";
			}
			return "%s/kuwo-fake.mp3";
		});
		lx.send('inited', {
			sources: {
				wy: { type: 'music', actions: ['musicUrl'], qualitys: ['128k', 'flac', 'hires'] },
				kw: { type: 'music', actions: ['musicUrl'], qualitys: ['128k'] }
			}
		});
	`, srv.URL, srv.URL, srv.URL, srv.URL)

	report := Validator{Network: netCfg}.Verify(context.Background(), script, nil, true)
	if report.Status != "partial" {
		t.Fatalf("expected partial status, got %q: %+v", report.Status, report)
	}
	if !report.Platforms["wy"].OK || !report.Platforms["wy"].Lossless {
		t.Fatalf("expected wy OK + lossless fallback to flac, got %+v", report.Platforms["wy"])
	}
	if report.Platforms["kw"].OK {
		t.Fatalf("expected kw 181521B fake audio to be rejected, got %+v", report.Platforms["kw"])
	}
}

func TestBuildLimitAndProxyParse(t *testing.T) {
	items := make([]proto.MusicSourceItem, proto.MaxMusicSources+1)
	for i := range items {
		items[i] = proto.MusicSourceItem{ID: fmt.Sprintf("ms_%02d", i)}
	}
	_, statuses := Build(context.Background(), items, "desktop", Network{})
	if len(statuses) != len(items) || statuses[0].State != "failed" {
		t.Fatalf("expected Build to reject >%d sources, got %+v", proto.MaxMusicSources, statuses[0])
	}
	if u, err := parseProxyURL("http://user:pass@proxy.example.com:8080"); err != nil || u.User == nil {
		t.Fatalf("expected authenticated proxy URL to parse, got u=%v err=%v", u, err)
	}
}

func TestSampleScriptsCompileAndParseMetadata(t *testing.T) {
	sampleDir := filepath.Join("..", "..", "示范文件", "0 优质")
	if _, err := os.Stat(sampleDir); err != nil {
		t.Skip("sample scripts directory not present")
	}
	count := 0
	err := filepath.WalkDir(sampleDir, func(path string, d os.DirEntry, err error) error {
		if err != nil || d.IsDir() || !strings.HasSuffix(strings.ToLower(d.Name()), ".js") {
			return err
		}
		raw, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		count++
		script := string(raw)
		if err := CheckScript(script); err != nil {
			t.Errorf("%s CheckScript failed: %v", d.Name(), err)
			return nil
		}
		if _, err := compile(script); err != nil {
			t.Errorf("%s goja.Compile failed: %v", d.Name(), err)
		}
		meta := ParseMetadata(script)
		if meta.Name == "" {
			t.Errorf("%s ParseMetadata returned empty @name", d.Name())
		}
		return nil
	})
	if err != nil {
		t.Fatalf("walk sample dir: %v", err)
	}
	if count == 0 {
		t.Fatalf("expected sample .js files in %s", sampleDir)
	}
}
