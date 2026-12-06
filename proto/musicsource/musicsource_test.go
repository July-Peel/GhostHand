package musicsource

import (
	"bytes"
	"compress/gzip"
	"context"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"slices"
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
		duration, interval := int64(269000), "04:29"
		if platform == "wy" {
			duration, interval = 205423, "03:25"
			if track.ID != "trk_wy_66842" || probeSpecs[platform].Query != "陈奕迅 十年" {
				t.Fatalf("unexpected NetEase probe: %+v", track)
			}
		}
		if track.DurationMS != duration || track.Interval != interval {
			t.Fatalf("referenceTrack(%s) duration=%d interval=%q, want %d / %s", platform, track.DurationMS, track.Interval, duration, interval)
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

func TestStackRangeErrorAndUpdateAlertGrace(t *testing.T) {
	const script = `
		function recurse() { recurse() }
		try {
			recurse()
			throw new Error('expected a stack limit')
		} catch (error) {
			if (!(error instanceof RangeError) || error.message !== 'Maximum call stack size exceeded') throw error
		}
		if (self !== window || global !== globalThis) throw new Error('invalid global aliases')
		lx.send('updateAlert', {log: 'Update available'})
		setTimeout(() => lx.send('inited', {
			sources: { wy: {type: 'music', actions: ['musicUrl'], qualitys: ['128k']} }
		}), 20)
	`
	box, err := NewSandbox(context.Background(), script, "desktop", Network{})
	if err != nil {
		t.Fatalf("initialize: %v", err)
	}
	defer box.Close()
	if !slices.Equal(box.caps["wy"].Qualitys, []string{"128k"}) || box.alert == nil || box.alert.Log != "Update available" {
		t.Fatalf("unexpected initialization: %+v, %+v", box.caps, box.alert)
	}
}

func TestAudioStreamingAndRequestCompatibility(t *testing.T) {
	payload := append([]byte("ID3"), bytes.Repeat([]byte{0x55}, 80<<10)...)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/short-range", "/unknown-short-range":
			total := "5000000"
			if r.URL.Path == "/unknown-short-range" {
				total = "*"
			}
			w.Header().Set("Content-Type", "audio/mpeg")
			w.Header().Set("Content-Range", "bytes 0-16383/"+total)
			w.WriteHeader(http.StatusPartialContent)
			_, _ = w.Write(payload[:16<<10])
		case "/stream", "/unknown-range":
			if r.Header.Get("Referer") != "" {
				w.WriteHeader(http.StatusForbidden)
				return
			}
			w.Header().Set("Content-Type", "audio/mpeg")
			if r.URL.Path == "/unknown-range" {
				w.Header().Set("Content-Range", "bytes 0-65535/*")
				w.WriteHeader(http.StatusPartialContent)
				payloadPrefix := payload[:64<<10]
				w.(http.Flusher).Flush()
				_, _ = w.Write(payloadPrefix)
				return
			}
			w.(http.Flusher).Flush()
			_, _ = w.Write(payload)
		case "/redirect":
			w.Header().Set("Location", "/gzip")
			w.WriteHeader(http.StatusFound)
		case "/gzip":
			if r.Header.Get("Accept-Encoding") != "gzip" || r.UserAgent() != browserUserAgent {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			w.Header().Set("Content-Encoding", "gzip")
			gz := gzip.NewWriter(w)
			_, _ = io.WriteString(gz, `{"ok":true}`)
			_ = gz.Close()
		}
	}))
	defer server.Close()
	u, _ := url.Parse(server.URL)
	network := Network{AllowedHosts: []string{u.Hostname()}}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	short, err := network.OpenAudio(ctx, server.URL+"/short-range", "wy", true)
	if err != nil {
		t.Fatal(err)
	}
	shortBody, err := io.ReadAll(short.Body)
	short.Body.Close()
	if err != nil || len(shortBody) != 16<<10 || short.Status != http.StatusPartialContent || short.Size != 5000000 {
		t.Fatalf("unexpected known-length range: %+v, length %d, %v", short, len(shortBody), err)
	}
	if audio, err := network.OpenAudio(ctx, server.URL+"/unknown-short-range", "wy", true); err == nil {
		audio.Body.Close()
		t.Fatal("expected an unknown-length response with a short audio prefix to fail")
	}
	for _, path := range []string{"/stream", "/unknown-range"} {
		audio, err := network.OpenAudio(ctx, server.URL+path, "wy", true)
		if err != nil {
			t.Fatalf("OpenAudio(%q): %v", path, err)
		}
		body, err := io.ReadAll(audio.Body)
		audio.Body.Close()
		if err != nil || len(body) < 64<<10 || audio.Format != "mp3" || audio.Size != -1 {
			t.Fatalf("unexpected streaming audio on %s: %+v, length %d, %v", path, audio, len(body), err)
		}
	}
	box := Sandbox{network: network}
	options := map[string]any{"follow_max": int64(0), "headers": map[string]any{"Accept-Encoding": "br"}}
	req, err := buildRequest(server.URL+"/redirect", options)
	if err != nil {
		t.Fatal(err)
	}
	manual, _, err := box.doRequest(req.WithContext(ctx), requestRedirects(options))
	if err != nil {
		t.Fatal(err)
	}
	if manual["statusCode"] != http.StatusFound || manual["headers"].(map[string]string)["location"] != "/gzip" {
		t.Fatalf("unexpected manual redirect: %+v", manual)
	}
	_, raw, err := box.doRequest(req.WithContext(ctx), requestRedirects(nil))
	if err != nil || string(raw) != `{"ok":true}` {
		t.Fatalf("unexpected decompressed body: %q, %v", raw, err)
	}
}

func TestFakeIPOptIn(t *testing.T) {
	ctx := context.Background()
	if _, err := (Network{}).addresses(ctx, "198.18.0.40"); err == nil {
		t.Fatal("expected fake-IP addresses to require opt-in")
	}
	network := Network{AllowFakeIP: true}
	if addresses, err := network.addresses(ctx, "198.18.0.40"); err != nil || len(addresses) != 1 {
		t.Fatalf("fake-IP opt-in: %v, %v", addresses, err)
	}
	if _, err := network.addresses(ctx, "10.0.0.1"); err == nil {
		t.Fatal("fake-IP opt-in must keep private addresses blocked")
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
	if time.Since(start) > 3*time.Second {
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
	mp3Payload := append([]byte("ID3\x03\x00\x00\x00\x00\x00\x00"), bytes.Repeat([]byte{0x55}, 4<<20)...)
	flacPayload := append([]byte("fLaC"), bytes.Repeat([]byte{0x11}, 12<<20)...)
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
	netCfg := Network{
		AllowedHosts: []string{u.Hostname()},
		catalogTransport: roundTripFunc(func(*http.Request) (*http.Response, error) {
			return catalogResponse(http.StatusOK, "{}"), nil
		}),
	}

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
	if wy := report.Platforms["wy"]; wy.CatalogOK == nil || *wy.CatalogOK || !strings.Contains(wy.CatalogError, "trk_wy_66842") {
		t.Fatalf("expected wy to report a missing catalog reference despite successful playback: %+v", wy)
	}
	if report.Platforms["kw"].OK || report.Platforms["kw"].FailureKind != "trial" {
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
