package musicsource

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"
	"unicode/utf8"

	"ghosthand/proto"
)

const (
	kuwoProbeResult  = `{"abslist":[{"MUSICRID":"MUSIC_228908","SONGNAME":"晴天","ARTIST":"周杰伦","DURATION":"269"}]}`
	kugouProbeResult = `{"data":{"lists":[{"FileHash":"B3A52A7A958BF0AED0EBFBA2E9A818B7","SongName":"晴天","SingerName":"周杰伦","Duration":"269"}]}}`
)

func catalogResponse(status int, content string) *http.Response {
	return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(content))}
}

func buildTestRegistry(t *testing.T, network Network, items ...proto.MusicSourceItem) *Registry {
	t.Helper()
	registry, statuses := Build(context.Background(), items, "desktop", network)
	t.Cleanup(registry.Close)
	for _, status := range statuses {
		if status.State != "loaded" {
			t.Fatalf("source initialization: %+v", status)
		}
	}
	return registry
}

func TestResolveUsesDirectedCatalogAndKeepsAudioStream(t *testing.T) {
	payload := append([]byte("fLaC"), bytes.Repeat([]byte{0x11}, 16<<20)...)
	for _, reused := range []bool{false, true} {
		t.Run(fmt.Sprintf("cached=%v", reused), func(t *testing.T) {
			release := make(chan struct{})
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "audio/flac")
				w.Header().Set("Content-Length", strconv.Itoa(len(payload)))
				_, _ = w.Write(payload[:64<<10])
				w.(http.Flusher).Flush()
				select {
				case <-r.Context().Done():
				case <-release:
					_, _ = w.Write(payload[64<<10:])
				}
			}))
			defer server.Close()
			ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			var kwRequests atomic.Int32
			network := Network{
				AllowedHosts: []string{"127.0.0.1"},
				catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
					switch req.URL.Hostname() {
					case "search.kuwo.cn":
						kwRequests.Add(1)
						for k, want := range map[string]string{
							"vipver": "1", "ver": "kwplayer_ar_9.2.2.1", "uid": "794762570",
							"cluster": "0", "strategy": "2012", "issubtitle": "1", "rn": "10",
						} {
							if got := req.URL.Query().Get(k); got != want {
								t.Errorf("Kuwo query %s = %q, want %q", k, got, want)
							}
						}
						if got := req.URL.Query().Get("all"); got != referenceProbeQuery && (!reused || got != "晴天 周杰伦") {
							t.Errorf("unexpected Kuwo query %q", got)
						}
						return catalogResponse(http.StatusOK, kuwoProbeResult), nil
					case "songsearch.kugou.com":
						return catalogResponse(http.StatusOK, kugouProbeResult), nil
					default:
						if !reused {
							t.Errorf("resolve searched an unsupported platform: %s", req.URL.Hostname())
						}
						return catalogResponse(http.StatusOK, "{}"), nil
					}
				}),
			}
			registry := buildTestRegistry(t, network, proto.MusicSourceItem{Name: "kuwo-only", Script: fmt.Sprintf(`
				lx.on('request', ({ source, action, info }) => {
					if (source === 'kw' && info.musicInfo.rid === '228908' && info.type === 'flac') return %q;
				});
				lx.send('inited', { sources: { kw: { actions: ['musicUrl'], qualitys: ['flac'] } } });
			`, server.URL)})
			platform, query := "kg", referenceProbeQuery
			if reused {
				platform, query = "all", "晴天 周杰伦"
			}
			tracks := registry.Search(ctx, query, platform, 1, 10).Tracks
			index := slices.IndexFunc(tracks, func(track Track) bool { return track.Platform == "kg" })
			if index < 0 || !reused && index != 0 {
				t.Fatalf("missing Kugou track: %+v", tracks)
			}
			result, err := registry.Resolve(ctx, tracks[index], "flac")
			if err != nil {
				t.Fatal(err)
			}
			defer result.Audio.Body.Close()
			if result.Source != "kuwo-only" || result.Track.ID != "trk_kw_228908" || result.Audio.Format != "flac" {
				t.Fatalf("unexpected resolution: %+v", result)
			}
			close(release)
			raw, err := io.ReadAll(result.Audio.Body)
			if err != nil || !bytes.Equal(raw, payload) {
				t.Fatalf("audio after Resolve: %d bytes, %v", len(raw), err)
			}
			if got := kwRequests.Load(); got != 1 {
				t.Errorf("Kuwo catalog requests = %d, want 1", got)
			}
		})
	}
}

func TestResolveAggregatesPlatformErrorsAndSkipsQualities(t *testing.T) {
	network := Network{catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
		switch req.URL.Hostname() {
		case "music.163.com":
			return catalogResponse(http.StatusOK, `{"result":{"songs":[{"id":186016,"name":"晴天","artists":[{"name":"周杰伦"}],"duration":269000}]}}`), nil
		case "jadeite.migu.cn":
			return catalogResponse(http.StatusOK, `{"songs":[{"copyrightId":"60054701923","name":"晴天","singer":"周杰伦"}]}`), nil
		case "c.y.qq.com":
			return catalogResponse(http.StatusInternalServerError, ""), nil
		default:
			return catalogResponse(http.StatusOK, "{}"), nil
		}
	})}
	registry := buildTestRegistry(t, network, proto.MusicSourceItem{Name: "broken", Script: `
		lx.on('request', async ({ source, info }) => {
			console.log(source + ':' + info.type);
			if (source === 'wy') throw new Error('lookup example.invalid: no such host');
			if (source === 'mg') throw new TypeError("Cannot read property 'url' of undefined");
		});
		const caps = { actions: ['musicUrl'], qualitys: ['flac', '320k', '128k'] };
		lx.send('inited', { sources: { kg: caps, mg: caps, wy: caps, kw: caps, tx: caps } });
	`})
	track, _ := referenceTrack("kg")
	_, err := registry.Resolve(context.Background(), track, "flac")
	if err == nil {
		t.Fatal("expected resolve failure")
	}
	message := err.Error()
	for _, want := range []string{
		"E_MUSIC_RESOLVE_FAILED", "kg[broken]: source returned no result", "mg[broken]: TypeError",
		"wy[broken]: Error: lookup example.invalid: no such host", "kw[broken]: no matching track in catalog", "tx[broken]: catalog search: HTTP 500",
	} {
		if !strings.Contains(message, want) {
			t.Errorf("missing %q in %q", want, message)
		}
	}
	logs := strings.Join(registry.entries[0].sandbox.Logs(), "\n")
	for platform, want := range map[string]int{"kg": 2, "mg": 1, "wy": 1} {
		if got := strings.Count(logs, platform+":"); got != want {
			t.Errorf("%s attempts = %d, want %d, logs: %s", platform, got, want, logs)
		}
	}
}

func TestSearchPreservesPlatformsAndRanksCompleteMetadataFirst(t *testing.T) {
	registry := buildTestRegistry(t, Network{catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
		switch req.URL.Hostname() {
		case "search.kuwo.cn":
			return catalogResponse(http.StatusOK, kuwoProbeResult), nil
		case "songsearch.kugou.com":
			return catalogResponse(http.StatusOK, `{"data":{"lists":[
				{"FileHash":"A","SongName":"晴天","SingerName":"周杰伦"},
				{"FileHash":"B","SongName":"晴天","SingerName":"周杰伦"}
			]}}`), nil
		case "music.163.com":
			return catalogResponse(http.StatusOK, `{"result":{"songs":[{"id":186016,"name":"晴天","artists":[{"name":"周杰伦"}]}]}}`), nil
		default:
			return catalogResponse(http.StatusOK, "{}"), nil
		}
	})}, proto.MusicSourceItem{VerifiedPlatforms: []string{"kg"}, FailedPlatforms: []string{"wy"}, Script: `
		lx.on('request', () => undefined);
		const caps = { actions: ['musicUrl'], qualitys: ['320k'] };
		lx.send('inited', { sources: { kg: caps, kw: caps, wy: caps } });
	`})
	result := registry.Search(context.Background(), referenceProbeQuery, "all", 1, 3)
	if len(result.Tracks) != 3 || result.Tracks[0].Platform != "kw" || result.Tracks[1].Platform != "kg" || result.Tracks[2].Platform != "wy" {
		t.Fatalf("unexpected platform ranking/reservation: %+v", result.Tracks)
	}
	if len(result.Tracks[2].AvailableQualities) != 0 {
		t.Errorf("cooling platform advertises qualities: %+v", result.Tracks[2])
	}
}

func TestResolveReportsContextAndBoundsDiagnostics(t *testing.T) {
	registry := buildTestRegistry(t, Network{}, proto.MusicSourceItem{Script: `
		lx.on('request', () => undefined);
		lx.send('inited', { sources: { kw: { actions: ['musicUrl'] } } });
	`})
	track, _ := referenceTrack("kw")
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	expired, stop := context.WithDeadline(context.Background(), time.Now().Add(-time.Second))
	defer stop()
	for _, tc := range []struct {
		ctx  context.Context
		want string
	}{
		{cancelled, "cancelled"},
		{expired, "timeout"},
	} {
		_, err := registry.Resolve(tc.ctx, track, "flac")
		if !errors.Is(err, tc.ctx.Err()) || !strings.Contains(err.Error(), tc.want) {
			t.Errorf("resolve cancellation: got %v, want %s", err, tc.want)
		}
	}
	failures := make(resolveFailures)
	for i := 0; i < 10; i++ {
		failures.add(fmt.Sprintf("platform%d", i), strings.Repeat("网络错误", 100), false)
	}
	err := failures.err(context.DeadlineExceeded)
	if len(err.Error()) > 1024 || !utf8.ValidString(err.Error()) || !strings.Contains(err.Error(), "platform0:") || !errors.Is(err, context.DeadlineExceeded) {
		t.Errorf("invalid bounded diagnostics: %v", err)
	}
}

func TestDecodeQQMusicItemSong(t *testing.T) {
	network := Network{catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
		if deadline, ok := req.Context().Deadline(); !ok || time.Until(deadline) > 3500*time.Millisecond {
			t.Errorf("missing short QQ Music deadline: %v", deadline)
		}
		return catalogResponse(http.StatusOK, `{"req_0":{"data":{"body":{"song":{"list":[{"item_song":[
			{"mid":"0039MnYb0qxYhV","name":"晴天","singer":[{"name":"周杰伦"}],"file":{"media_mid":"003Qui1q2u1Zho"}}
		]}]}}}}}`), nil
	})}
	result, err := network.Search(context.Background(), "tx", referenceProbeQuery, 1, 10)
	if err != nil || len(result.Tracks) != 1 || result.Tracks[0].ID != "trk_tx_0039MnYb0qxYhV" ||
		field(result.Tracks[0].Info, "mediaId") != "003Qui1q2u1Zho" {
		t.Fatalf("nested QQ Music search result: %+v, %v", result, err)
	}
}

func TestOnlineMusicCatalogs(t *testing.T) {
	if os.Getenv("GH_MUSIC_ONLINE_TEST") != "1" {
		t.Skip("set GH_MUSIC_ONLINE_TEST=1 to check the live music catalogs")
	}
	network := NetworkFromEnvironment()
	for _, platform := range Platforms {
		t.Run(platform, func(t *testing.T) {
			t.Parallel()
			reference, _ := referenceTrack(platform)
			result, err := network.Search(context.Background(), platform, probeSpecs[platform].Query, 1, resolveCatalogLimit)
			if err != nil {
				t.Fatal(err)
			}
			if !slices.ContainsFunc(result.Tracks, func(track Track) bool { return track.ID == reference.ID }) {
				t.Fatalf("reference %s missing from %d catalog results", reference.ID, len(result.Tracks))
			}
		})
	}
}
