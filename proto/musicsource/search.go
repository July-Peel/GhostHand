package musicsource

import (
	"context"
	"crypto/md5"
	"encoding/json"
	"fmt"
	"html"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"regexp"
	"slices"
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
		return strconv.FormatInt(value,10)
	case uint64:
		return strconv.FormatUint(value,10)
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
	t := Track{Platform: platform, Title: field(m, "name", "title", "songName", "SongName", "SONGNAME", "audioName"), Artist: field(m, "singer", "artist", "artistName", "singerName", "SingerName", "ARTIST", "singers"), Album: field(m, "albumName", "album", "AlbumName", "ALBUM"), Picture: field(m, "pic", "picUrl", "cover", "img"), Info: map[string]any{}}
	t.Title = cleanMetadata(t.Title)
	t.Artist = cleanMetadata(t.Artist)
	if t.Artist == "" {
		for _, key := range []string{"singer", "singers", "artists", "ar", "singerList", "singerName", "artist"} {
			if t.Artist = artistName(m[key]); t.Artist != "" {
				break
			}
		}
	}
	if t.Album == "" {
		for _, key := range []string{"album", "al"} {
			if a, ok := m[key].(map[string]any); ok {
				t.Album = field(a, "name", "title")
				if t.Picture == "" {
					t.Picture = field(a, "picUrl", "pic")
				}
			}
		}
	}
	for k, v := range m {
		t.Info[k] = v
	}
	id := field(m, "songmid", "mid", "id", "songId", "songid", "hash", "rid", "copyrightId", "audioId")
	switch platform {
	case "wy":
		id = field(m, "songId", "id", "songmid")
	case "tx":
		id = field(m, "songmid", "mid", "id")
		media := field(m, "strMediaMid", "mediaId", "media_mid")
		if f, ok := m["file"].(map[string]any); ok && media == "" {
			media = field(f, "media_mid")
		}
		t.Info["strMediaMid"], t.Info["mediaId"] = media, media
	case "kg":
		id = field(m, "hash", "FileHash", "fileHash", "id")
		t.Info["hash"] = id
		t.Info["albumId"] = field(m, "albumId", "AlbumID", "album_id")
	case "kw":
		id = strings.TrimPrefix(field(m, "rid", "MUSICRID", "musicrid", "id", "songmid"), "MUSIC_")
		t.Info["rid"] = id
	case "mg":
		id = field(m, "copyrightId", "copyrightID", "id", "songmid")
		t.Info["copyrightId"] = id
	}
	if id == "" || t.Title == "" {
		return Track{}, false
	}
	t.Info["id"], t.Info["songmid"], t.Info["mid"] = id, id, id
	t.Info["songId"] = id
	switch platform {
	case "tx":
		t.Info["songId"] = field(m, "songId", "songid", "id")
	case "mg":
		if songID := field(m, "songId", "songid"); songID != "" {
			t.Info["songId"] = songID
		}
	}
	for _, key := range []string{"hash", "rid", "strMediaMid", "mediaId", "copyrightId"} {
		if t.Info[key] == nil {
			t.Info[key] = ""
		}
	}
	duration, _ := strconv.ParseFloat(field(m, "duration_ms", "dt", "duration", "Duration", "DURATION", "interval", "length"), 64)
	if field(m, "duration_ms", "dt") == "" && duration < 10000 {
		duration *= 1000
	}
	t.DurationMS = int64(duration)
	t.Interval = field(m, "interval")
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
	return t, true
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
		timeout = 1500 * time.Millisecond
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
	resp, err := client.Do(req)
	if err != nil {
		return SearchResult{}, requestFailure(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return SearchResult{}, fmt.Errorf("%s search HTTP %d", platform, resp.StatusCode)
	}
	decoder := json.NewDecoder(io.LimitReader(resp.Body, MaxResponse))
	decoder.UseNumber()
	var data any
	if err := decoder.Decode(&data); err != nil {
		return SearchResult{}, err
	}
	if body, ok := data.(map[string]any); ok && platform == "tx" {
		if code := field(body, "code"); code != "" && code != "0" {
			return SearchResult{}, fmt.Errorf("tx search service code %s", code)
		}
	}
	return decodeSearch(platform, data, limit), nil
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

func artistIdentity(value string) string {
	parts := strings.FieldsFunc(value, func(r rune) bool { return strings.ContainsRune("、/&＆,，;；", r) })
	for i, part := range parts {
		parts[i] = identity(part)
	}
	slices.Sort(parts)
	return strings.Join(parts, "")
}

func Matches(a, b Track) bool {
	if identity(a.Title) != identity(b.Title) || identity(a.Title) == "" {
		return false
	}
	if artistIdentity(a.Artist) == "" || artistIdentity(a.Artist) != artistIdentity(b.Artist) {
		return false
	}
	if a.DurationMS > 0 && b.DurationMS > 0 && (a.DurationMS-b.DurationMS > 4000 || b.DurationMS-a.DurationMS > 4000) {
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
