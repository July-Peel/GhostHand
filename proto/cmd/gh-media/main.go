// Command gh-media is the isolated, one-request music adapter for the Rust migration.
// It owns no device keys, listener, database or output paths. The caller supplies
// a single JSON document on stdin and reads one JSON line and optional audio.
package main

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"os"
	"runtime/debug"
	"slices"
	"strings"
	"time"

	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

type request struct {
	Action      string
	Script      string
	URL         string
	Environment string
	Platforms   []string
	Lossless    bool
	Sources     []proto.MusicSourceItem
	Keyword     string
	Platform    string
	Page        int
	Limit       int
	TrackID     string `json:"track_id"`
	SongID      string `json:"song_id"`
	Identity    map[string]string
	Title       string
	Artist      string
	Album       string
	DurationMS  int64 `json:"duration_ms"`
	Quality     string
	Lyric       bool
}

func reply(v any) {
	if json.NewEncoder(os.Stdout).Encode(v) != nil {
		os.Exit(1)
	}
}
func failure(code string) { reply(map[string]string{"error": code}) }

// Only stable catalog identifiers survive across sandbox invocations. Never
// export the provider's raw metadata, request headers, or media URLs.
func identity(info map[string]any) map[string]string {
	out := map[string]string{}
	for _, key := range []string{"songId", "albumId", "albumMid", "strMediaMid", "mediaId", "albumAudioId", "hash", "rid", "copyrightId"} {
		id, _ := info[key].(string)
		if id == "" || len(id) > 256 || strings.IndexFunc(id, func(c rune) bool {
			return !(c >= '0' && c <= '9' || c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c == '_' || c == '-' || c == '.')
		}) >= 0 {
			continue
		}
		out[key] = id
	}
	return out
}

func main() {
	debug.SetMemoryLimit(192 << 20)
	ctx, cancel := context.WithTimeout(context.Background(), 120*time.Second)
	defer cancel()
	var q request
	if json.NewDecoder(io.LimitReader(os.Stdin, 32<<20)).Decode(&q) != nil {
		failure("E_TOOL_ARGUMENTS")
		return
	}
	network := musicsource.NetworkFromEnvironment()
	env := "desktop"
	if q.Environment == "mobile" {
		env = "mobile"
	}
	switch q.Action {
	case "verify":
		if len(q.Script) > proto.MaxMusicScript || len(q.Platforms) > 16 {
			failure("E_TOOL_ARGUMENTS")
			return
		}
		v := musicsource.Validator{Network: network, Environment: env}
		report := v.Verify(ctx, q.Script, q.Platforms, q.Lossless)
		report.Logs = nil
		reply(report)
		return
	case "import":
		u, err := musicsource.HTTPURL(q.URL)
		if err != nil || u.User != nil {
			failure("E_MUSIC_SOURCE_URL")
			return
		}
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, u.String(), nil)
		if err != nil {
			failure("E_MUSIC_SOURCE_URL")
			return
		}
		resp, err := network.Client().Do(req)
		if err != nil {
			failure("E_MUSIC_SOURCE_URL")
			return
		}
		defer resp.Body.Close()
		data, err := io.ReadAll(io.LimitReader(resp.Body, proto.MaxMusicScript+1))
		if resp.StatusCode != 200 || err != nil || len(data) > proto.MaxMusicScript || musicsource.CheckScript(string(data)) != nil {
			failure("E_MUSIC_SOURCE_INVALID")
			return
		}
		reply(map[string]string{"script": string(data)})
		return
	case "search", "download", "load":
	default:
		failure("E_TOOL_ARGUMENTS")
		return
	}
	if len(q.Sources) == 0 || len(q.Sources) > proto.MaxMusicSources {
		failure("E_MUSIC_NO_SOURCE")
		return
	}
	for _, item := range q.Sources {
		if len(item.Script) > proto.MaxMusicScript || proto.SHA256([]byte(item.Script)) != item.SHA256 {
			failure("E_MUSIC_SOURCE_INVALID")
			return
		}
	}
	registry, statuses := musicsource.Build(ctx, q.Sources, env, network)
	defer registry.Close()
	if q.Action == "load" {
		reply(map[string]any{"sources": statuses})
		return
	}
	if len(registry.Names()) == 0 {
		failure("E_MUSIC_NO_SOURCE")
		return
	}
	if q.Action == "search" {
		if q.Keyword == "" || len(q.Keyword) > 1024 || q.Limit < 1 || q.Limit > 50 || q.Page < 1 || q.Page > 10000 ||
			(q.Platform != "all" && !slices.Contains(musicsource.Platforms, q.Platform)) {
			failure("E_TOOL_ARGUMENTS")
			return
		}
		result := registry.Search(ctx, q.Keyword, q.Platform, q.Page, q.Limit)
		ids := map[string]map[string]string{}
		for i := range result.Tracks {
			track := &result.Tracks[i]
			track.Picture = ""
			ids[track.ID] = identity(track.Info)
		}
		if result.Tracks == nil {
			result.Tracks = []musicsource.Track{}
		}
		reply(map[string]any{"tracks": result.Tracks, "total": result.Total, "identities": ids})
		return
	}
	var track musicsource.Track
	var found bool
	if q.TrackID != "" && q.SongID != "" && slices.Contains(musicsource.Platforms, q.Platform) {
		info := map[string]any{"id": q.SongID, "name": q.Title, "singer": q.Artist, "albumName": q.Album, "duration_ms": q.DurationMS}
		extra := map[string]any{}
		for k, v := range q.Identity {
			extra[k] = v
		}
		for k, v := range identity(extra) {
			info[k] = v
		}
		track, found = musicsource.NewTrack(q.Platform, info)
		if track.ID != q.TrackID {
			found = false
		}
	} else if q.TrackID == "" && q.Title != "" {
		track, found = registry.FindTrack(ctx, strings.TrimSpace(q.Title+" "+q.Artist), q.Quality)
	}
	if !found {
		failure("E_MUSIC_TRACK_NOT_FOUND")
		return
	}
	resolved, err := registry.Resolve(ctx, track, q.Quality)
	if err != nil {
		failure("E_MUSIC_DOWNLOAD_FAILED")
		return
	}
	defer resolved.Audio.Body.Close()
	const maxAudio = 128 << 20
	if resolved.Audio.Size > maxAudio {
		failure("E_MUSIC_DOWNLOAD_FAILED")
		return
	}
	lyric := ""
	if q.Lyric {
		lyric = resolved.Lyrics(ctx)
		if len(lyric) > 256<<10 {
			lyric = ""
		}
	}
	reply(map[string]any{"format": resolved.Audio.Format, "size": resolved.Audio.Size, "quality": resolved.Quality,
		"track_id": track.ID, "duration_ms": track.DurationMS, "title": track.Title, "artist": track.Artist, "lyric": lyric})
	count, err := io.Copy(os.Stdout, io.LimitReader(resolved.Audio.Body, maxAudio+1))
	if err != nil || count > maxAudio || (resolved.Audio.Size > 0 && count != resolved.Audio.Size) || registry.CheckResolvedSize(&resolved, count) != nil {
		os.Exit(1)
	}
}
