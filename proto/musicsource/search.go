package musicsource

import (
	"context"
	"crypto/md5"
	"encoding/json"
	"errors"
	"fmt"
	"html"
	"io"
	"log/slog"
	"maps"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"
)

type Track struct {
	ID                 string         `json:"track_id"`
	Platform           string         `json:"platform"`
	Title              string         `json:"title"`
	Artist             string         `json:"artist"`
	Album              string         `json:"album"`
	DurationMS         int64          `json:"duration_ms"`
	Interval           string         `json:"interval"`
	Picture            string         `json:"pic,omitempty"`
	AvailableQualities []string       `json:"available_qualities"`
	VersionTag         string         `json:"version_tag,omitempty"` // Recording version inferred from catalog metadata.
	IsOriginal         bool           `json:"is_original"`           // Whether metadata indicates the original studio recording.
	Info               map[string]any `json:"-"`
	catalogQuery       string
}

var tagsHTML = regexp.MustCompile("<[^>]+>")

func cleanMetadata(value string) string {
	return strings.TrimSpace(html.UnescapeString(tagsHTML.ReplaceAllString(value, "")))
}

func scalar(v any) string {
	switch value := v.(type) {
	case string:
		return strings.TrimSpace(value)
	case json.Number:
		return value.String()
	case float64:
		return strconv.FormatFloat(value, 'f', -1, 64)
	case int:
		return strconv.Itoa(value)
	case int64:
		return strconv.FormatInt(value, 10)
	case uint64:
		return strconv.FormatUint(value, 10)
	}
	return ""
}
func field(m map[string]any, names ...string) string {
	for _, name := range names {
		if v := scalar(m[name]); v != "" {
			return v
		}
	}
	return ""
}
func artistName(v any) string {
	if name := scalar(v); name != "" {
		return name
	}
	if rows, ok := v.([]any); ok {
		var names []string
		for _, row := range rows {
			if m, ok := row.(map[string]any); ok {
				if name := field(m, "name", "nameCN", "artistName", "singerName"); name != "" {
					names = append(names, name)
				}
			} else if name := scalar(row); name != "" {
				names = append(names, name)
			}
		}
		return strings.Join(names, " / ")
	}
	return ""
}
func NewTrack(platform string, m map[string]any) (Track, bool) {
	originalMeta, _ := m["meta"].(map[string]any)
	get := func(keys ...string) string {
		if value := field(m, keys...); value != "" {
			return value
		}
		return field(originalMeta, keys...)
	}
	t := Track{Platform: platform, Title: get("name", "title", "songName", "SongName", "SONGNAME", "audioName"), Artist: get("singer", "artist", "artistName", "singerName", "SingerName", "ARTIST", "singers"), Album: get("albumName", "album", "AlbumName", "ALBUM"), Picture: get("pic", "picUrl", "cover", "img"), Info: maps.Clone(m)}
	t.Title = cleanMetadata(t.Title)
	t.Artist = cleanMetadata(t.Artist)
	if t.Artist == "" {
		for _, key := range []string{"singer", "singers", "artists", "ar", "singerList", "singerName", "artist"} {
			if t.Artist = artistName(m[key]); t.Artist != "" {
				break
			}
		}
	}
	meta := make(map[string]any, len(originalMeta)+12)
	maps.Copy(meta, originalMeta)
	set := func(key, value string) {
		if value != "" {
			t.Info[key], meta[key] = value, value
		} else {
			delete(t.Info, key)
			delete(meta, key)
		}
	}
	album := trackAlbum(m)
	if album == nil {
		album = trackAlbum(originalMeta)
	}
	if t.Album == "" {
		t.Album = field(album, "name", "title", "albumName")
	}
	t.Album = cleanMetadata(t.Album)
	if t.Picture == "" {
		t.Picture = field(album, "picUrl", "pic", "cover")
	}
	albumID := get("albumId", "albumid", "albumID", "AlbumID", "ALBUMID", "album_id")
	if albumID == "" {
		albumID = field(album, "id", "albumId", "albumid")
	}
	albumMid := get("albumMid", "albumMID", "albummid", "album_mid")
	if albumMid == "" {
		albumMid = field(album, "mid", "albumMid")
	}
	set("albumId", albumID)
	set("albumMid", albumMid)
	set("albumName", t.Album)
	hash := get("hash", "FileHash", "fileHash")
	songID := get("songId", "songid", "song_id")
	id := get("songmid", "mid", "id", "songId", "songid", "hash", "rid", "copyrightId", "audioId")
	switch platform {
	case "wy":
		id = get("songId", "id", "songmid", "mid")
		songID = id
	case "tx":
		id = get("songmid", "songMid", "mid", "id", "songId", "songid")
		media := get("strMediaMid", "mediaId", "media_mid")
		if f, ok := m["file"].(map[string]any); ok && media == "" {
			media = field(f, "media_mid", "mediaMid")
		}
		set("strMediaMid", media)
		set("mediaId", media)
		if candidate := get("id"); songID == "" {
			if _, err := strconv.ParseUint(candidate, 10, 64); err == nil {
				songID = candidate
			}
		}
	case "kg":
		if hash == "" {
			hash = get("id", "songmid", "songId")
		}
		id = hash
		set("albumAudioId", get("albumAudioId", "album_audio_id", "AlbumAudioID", "audioId", "Audioid", "audio_id"))
	case "kw":
		id = strings.TrimPrefix(get("rid", "MUSICRID", "musicrid", "id", "songmid", "songId"), "MUSIC_")
		set("rid", id)
	case "mg":
		id = get("copyrightId", "copyrightID", "id", "songmid", "songId")
		set("copyrightId", id)
	}
	if id == "" || t.Title == "" {
		return Track{}, false
	}
	set("id", id)
	set("songmid", id)
	set("mid", id)
	if songID == "" && platform != "tx" {
		songID = id
	}
	set("songId", songID)
	set("hash", hash)
	for _, key := range []string{"rid", "strMediaMid", "mediaId", "copyrightId", "albumAudioId"} {
		value := field(t.Info, key)
		if value == "" {
			value = field(meta, key)
		}
		set(key, value)
	}
	// LX's common meta.songId can identify a track even if a platform has
	// no separate numeric songId (for example a QQ track with only a mid).
	if songID == "" {
		meta["songId"] = id
	}
	t.Info["meta"] = meta
	duration, _ := strconv.ParseFloat(get("duration_ms", "dt", "duration", "Duration", "DURATION", "interval", "length"), 64)
	if get("duration_ms", "dt") == "" && duration < 10000 {
		duration *= 1000
	}
	t.DurationMS = int64(duration)
	t.Interval = get("interval")
	if strings.Contains(t.Interval, ":") && t.DurationMS == 0 {
		a, b, _ := strings.Cut(t.Interval, ":")
		mins, _ := strconv.ParseInt(a, 10, 64)
		secs, _ := strconv.ParseFloat(b, 64)
		t.DurationMS = mins*60000 + int64(secs*1000)
	}
	t.Interval = fmt.Sprintf("%02d:%02d", t.DurationMS/60000, t.DurationMS/1000%60)
	t.Info["name"], t.Info["singer"], t.Info["albumName"], t.Info["source"] = t.Title, t.Artist, t.Album, platform
	t.Info["interval"], t.Info["duration"] = t.Interval, t.DurationMS/1000
	t.ID = "trk_" + platform + "_" + id
	return tagTrack(t), true
}

func trackAlbum(m map[string]any) map[string]any {
	for _, key := range []string{"album", "al"} {
		if album, ok := m[key].(map[string]any); ok {
			return album
		}
	}
	if albums, ok := m["albums"].([]any); ok && len(albums) > 0 {
		album, _ := albums[0].(map[string]any)
		return album
	}
	return nil
}

type SearchResult struct {
	Tracks []Track
	Total  int
}

var Platforms = []string{"wy", "tx", "kg", "kw", "mg"}

func (n Network) Search(ctx context.Context, platform, keyword string, page, limit int) (result SearchResult, err error) {
	started := time.Now()
	defer func() {
		slog.Debug("music catalog search", "platform", platform, "elapsed_ms", time.Since(started).Milliseconds(), "tracks", len(result.Tracks), "error", err)
	}()
	q := url.QueryEscape(keyword)
	endpoint := map[string]string{
		"wy": fmt.Sprintf("https://music.163.com/api/search/get/web?s=%s&type=1&limit=%d&offset=%d", q, limit, (page-1)*limit),
		"tx": fmt.Sprintf("https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w=%s&p=%d&n=%d&format=json&new_json=1", q, page, limit),
		"kg": fmt.Sprintf("https://songsearch.kugou.com/song_search_v2?platform=AndroidFilter&iscorrection=1&keyword=%s&hifiquality=0&pagesize=%d&PrivilegeFilter=0&page=%d", q, limit, page),
		"kw": fmt.Sprintf("https://search.kuwo.cn/r.s?all=%s&pn=%d&rn=%d&ft=music&client=kt&encoding=utf8&rformat=json&mobi=1&show_copyright_off=1&newver=1&vermerge=1&vipver=1&ver=kwplayer_ar_9.2.2.1&uid=794762570&cluster=0&strategy=2012&issubtitle=1", q, page-1, limit),
		"mg": fmt.Sprintf("https://jadeite.migu.cn/music_search/v3/search/searchAll?isCorrect=0&isCopyright=1&searchSwitch=%s&pageSize=%d&text=%s&pageNo=%d&sort=0&sid=USS",
			url.QueryEscape(`{"song":1,"album":0,"singer":0,"tagSong":1,"mvSong":0,"bestShow":1,"songlist":0,"lyricSong":0}`), limit, q, page),
	}[platform]
	if endpoint == "" {
		return SearchResult{}, fmt.Errorf("unknown metadata platform %s", platform)
	}
	timeout := 7 * time.Second
	if platform == "tx" {
		timeout = 3500 * time.Millisecond
	}
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, "GET", endpoint, nil)
	if err != nil {
		return SearchResult{}, err
	}
	req.Header.Set("User-Agent", "Mozilla/5.0")
	switch platform {
	case "tx":
		req.Header.Set("Referer", "https://y.qq.com/")
	case "wy":
		req.Header.Set("Referer", "https://music.163.com/")
	case "kw":
		req.Header.Set("Referer", "https://www.kuwo.cn/")
	case "mg":
		const app = "yyapp2d16148780a1dcc7408e06336b98cfd50"
		const device = "963B7AA0D21511ED807EE5846EC87D20"
		const signatureKey = "6cdc72a439cef99a3418d2a78aa28c73"
		stamp := strconv.FormatInt(time.Now().UnixMilli(), 10)
		signature := md5.Sum([]byte(keyword + signatureKey + app + device + stamp))
		req.Header.Set("uiVersion", "A_music_3.6.1")
		req.Header.Set("deviceId", device)
		req.Header.Set("timestamp", stamp)
		req.Header.Set("sign", fmt.Sprintf("%x", signature))
		req.Header.Set("channel", "0146921")
		req.Header.Set("User-Agent", "Mozilla/5.0 (Linux; Android 11) AppleWebKit/534.30 Mobile Safari/534.30")
	}
	client := n.Client()
	if n.catalogTransport != nil {
		client.Transport = n.catalogTransport
	}
	data, err := readCatalog(client, req, platform)
	if err != nil && ctx.Err() == nil && retryCatalogRead(err) {
		data, err = readCatalog(client, req.Clone(ctx), platform)
	}
	if err != nil {
		return SearchResult{}, err
	}
	if body, ok := data.(map[string]any); ok && platform == "tx" {
		if code := field(body, "code"); code != "" && code != "0" {
			return SearchResult{}, fmt.Errorf("tx search service code %s", code)
		}
	}
	return decodeSearch(platform, data, limit), nil
}

func readCatalog(client *http.Client, req *http.Request, platform string) (any, error) {
	resp, err := client.Do(req)
	if err != nil {
		return nil, requestFailure(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return nil, fmt.Errorf("%s search HTTP %d", platform, resp.StatusCode)
	}
	decoder := json.NewDecoder(io.LimitReader(resp.Body, MaxResponse))
	decoder.UseNumber()
	var data any
	if err := decoder.Decode(&data); err != nil {
		return nil, err
	}
	return data, nil
}

func retryCatalogRead(err error) bool {
	if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
		return true
	}
	text := strings.ToLower(err.Error())
	return strings.Contains(text, "connection reset") || strings.Contains(text, "forcibly closed by the remote host")
}

func decodeSearch(platform string, data any, limit int) SearchResult {
	result := SearchResult{Tracks: []Track{}}
	seen := map[string]bool{}
	var walk func(any, int)
	walk = func(v any, depth int) {
		if len(result.Tracks) >= limit || depth > 12 {
			return
		}
		switch v := v.(type) {
		case map[string]any:
			if t, ok := NewTrack(platform, v); ok {
				if !seen[t.ID] {
					seen[t.ID] = true
					result.Tracks = append(result.Tracks, t)
				}
				return
			}
			count, _ := strconv.Atoi(field(v, "total", "songCount", "totalnum", "TOTAL", "totalCount", "sum"))
			result.Total = max(count, result.Total)
			for _, k := range []string{"list", "songs", "info", "abslist", "data", "result", "song", "musics", "musicList", "items", "item_song", "songResultData", "resultList", "lists", "body", "music.search.SearchCgiService", "req", "req_0", "req_1", "baseInfo", "simpleSongData"} {
				walk(v[k], depth+1)
			}
		case []any:
			for _, item := range v {
				if len(result.Tracks) >= limit {
					break
				}
				walk(item, depth+1)
			}
		}
	}
	walk(data, 0)
	result.Total = max(result.Total, len(result.Tracks))
	return result
}

func identity(s string) string {
	s = strings.ToLower(s)
	return strings.Map(func(r rune) rune {
		if unicode.IsLetter(r) || unicode.IsDigit(r) {
			return r
		}
		return -1
	}, s)
}

func Matches(a, b Track) bool {
	version := classifyTrackVersion(a)
	if version != classifyTrackVersion(b) || coreTitle(a.Title) == "" || coreTitle(a.Title) != coreTitle(b.Title) {
		return false
	}
	if !artistMatches(a.Artist, b.Artist) {
		return false
	}
	if version == versionOriginal && a.DurationMS >= 120_000 && b.DurationMS > 0 && b.DurationMS < 90_000 {
		return false
	}
	if a.DurationMS > 0 && b.DurationMS > 0 && (a.DurationMS-b.DurationMS > 15_000 || b.DurationMS-a.DurationMS > 15_000) {
		return false
	}
	return true
}

func searchConcurrent(ctx context.Context, jobs []func(context.Context) SearchResult) []SearchResult {
	results := make([]SearchResult, len(jobs))
	var wg sync.WaitGroup
	for i, job := range jobs {
		wg.Add(1)
		go func() { defer wg.Done(); results[i] = job(ctx) }()
	}
	wg.Wait()
	return results
}
