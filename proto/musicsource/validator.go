package musicsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"time"

	"ghosthand/proto"
)

type PlatformReport struct {
	OK            bool   `json:"ok"`
	ElapsedMS     int64  `json:"elapsed_ms"`
	HTTPStatus    int    `json:"http_status,omitempty"`
	Format        string `json:"format,omitempty"`
	Size          int64  `json:"size_bytes,omitempty"`
	Quality       string `json:"quality,omitempty"`
	Lossless      bool   `json:"lossless,omitempty"`
	Error         string `json:"error,omitempty"`
	LosslessError string `json:"lossless_error,omitempty"`
	ProbeTrack    string `json:"probe_track,omitempty"`
	ProbeOrigin   string `json:"probe_origin,omitempty"`
	CatalogOK     *bool  `json:"catalog_ok,omitempty"`
	CatalogError  string `json:"catalog_error,omitempty"`
}
type Report struct {
	Status       string                             `json:"status"`
	Summary      string                             `json:"summary"`
	Stage        int                                `json:"stage"`
	InitMS       int64                              `json:"init_ms"`
	Capabilities map[string]proto.MusicPlatformCaps `json:"declared_caps,omitempty"`
	Platforms    map[string]PlatformReport          `json:"platforms,omitempty"`
	UpdateAlert  *proto.MusicUpdateAlert            `json:"update_alert,omitempty"`
	Logs         []string                           `json:"console,omitempty"`
}
type Validator struct {
	Network     Network
	Environment string
}

func (v Validator) Verify(ctx context.Context, script string, platforms []string, lossless bool) Report {
	report := Report{Status: "failed", Stage: 1}
	program, err := compile(script)
	if err != nil {
		report.Summary = err.Error()
		return report
	}
	report.Stage = 2
	started := time.Now()
	env := v.Environment
	if env == "" {
		env = "desktop"
	}
	box, err := initialize(ctx, program, script, env, v.Network, true)
	report.InitMS = time.Since(started).Milliseconds()
	defer box.Close()
	report.Logs = box.Logs()
	report.UpdateAlert = box.alert
	if err != nil {
		report.Summary = err.Error()
		return report
	}
	if box.caps == nil {
		report.Status = "deprecated"
		report.Summary = "音源要求更新"
		return report
	}
	report.Stage = 3
	report.Capabilities = box.caps
	report.Platforms = map[string]PlatformReport{}
	keys := slices.Sorted(maps.Keys(box.caps))
	var selected []string
	for _, p := range keys {
		if len(platforms) == 0 || slices.Contains(platforms, p) {
			selected = append(selected, p)
		}
	}
	var ok []string
	directOnly := 0
	for _, platform := range selected {
		before := box.Logs()
		result := v.probe(ctx, box, platform, lossless)
		report.Platforms[platform] = result
		switch {
		case result.OK && (result.CatalogOK == nil || *result.CatalogOK):
			ok = append(ok, platform)
		case result.OK:
			directOnly++
		}
		logs := box.Logs()
		// The production log ring can overwrite initialization entries.
		overlap := min(len(before), len(logs))
		for overlap > 0 && !slices.Equal(before[len(before)-overlap:], logs[:overlap]) {
			overlap--
		}
		for _, entry := range logs[overlap:] {
			report.Logs = append(report.Logs, "["+platform+"] "+entry)
		}
	}
	if len(ok)+directOnly > 0 {
		report.Status = "partial"
		if len(ok) == len(keys) {
			report.Status = "verified"
		}
	}
	report.Summary = fmt.Sprintf("%d/%d 平台可用", len(ok), len(selected))
	if len(ok) > 0 {
		report.Summary += " (" + strings.Join(ok, ", ") + ")"
	}
	if directOnly > 0 {
		report.Summary += fmt.Sprintf(" · %d 个平台仅通过解析", directOnly)
	}
	return report
}

func (v Validator) probe(ctx context.Context, box *Sandbox, p string, lossless bool) (result PlatformReport) {
	started := time.Now()
	defer func() { result.ElapsedMS = time.Since(started).Milliseconds() }()
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	caps := box.caps[p]
	if !slices.Contains(caps.Actions, "musicUrl") {
		result.Error = "音源未提供 musicUrl"
		return
	}
	candidates := make([]string, 0, len(caps.Qualitys))
	for i := len(qualities) - 1; i >= 0; i-- {
		for _, declared := range caps.Qualitys {
			if Quality(declared) == qualities[i] {
				candidates = append(candidates, declared)
			}
		}
	}
	if len(caps.Qualitys) == 0 {
		candidates = QualityFallback("master", nil)
	}
	if len(candidates) == 0 {
		result.Error = "没有可用音质"
		return
	}
	playback := slices.Clone(candidates)
	slices.Reverse(playback)
	// Try the declared 320k and 128k variants first, then one other representative format.
	slices.SortStableFunc(playback, func(a, b string) int {
		rank := func(q string) int {
			switch Quality(q) {
			case "320k":
				return 0
			case "128k":
				return 1
			}
			return 2
		}
		return rank(a) - rank(b)
	})
	playback = playback[:min(len(playback), 3)]
	try := func(ctx context.Context, track Track, q string) (Audio, error) {
		raw, err := musicURL(ctx, box, track, q)
		if err != nil {
			return Audio{}, err
		}
		probe, cancel := context.WithTimeout(ctx, 8*time.Second)
		defer cancel()
		audio, err := v.Network.OpenAudio(probe, raw, p, true)
		if audio.Body != nil {
			audio.Body.Close()
		}
		return audio, err
	}
	var passing Track
	var firstErr error
	isTimeout := func(err error) bool {
		var timeout interface{ Timeout() bool }
		return errors.As(err, &timeout) && timeout.Timeout()
	}
	recordError := func(err error, status int) {
		if firstErr == nil || (isTimeout(firstErr) && !isTimeout(err)) {
			firstErr, result.Error, result.HTTPStatus = err, err.Error(), status
		}
	}
	check := func(ctx context.Context, t Track, origin string) bool {
		result.ProbeTrack, result.ProbeOrigin = t.ID, origin
		empty := 0
		for _, q := range playback {
			if ctx.Err() != nil {
				break
			}
			attempt, stop := context.WithTimeout(ctx, 6*time.Second)
			audio, err := try(attempt, t, q)
			stop()
			if err != nil {
				recordError(err, audio.Status)
				if errors.Is(err, errNoResult) {
					empty++
				} else {
					empty = 0
				}
				if empty >= 2 || platformFailure(err) {
					break
				}
				continue
			}
			passing = t
			result.HTTPStatus = audio.Status
			result.OK, result.Error, result.Format, result.Size, result.Quality = true, "", audio.Format, audio.Size, Quality(q)
			return true
		}
		return false
	}
	fallbackQuery := publicProbeQuery
	reference, hasReference := referenceTrack(p)
	if hasReference {
		fixed, stop := context.WithTimeout(ctx, 7*time.Second)
		check(fixed, reference, "fixed")
		stop()
	} else {
		fallbackQuery = referenceProbeQuery
	}
	if !result.OK && ctx.Err() == nil {
		queries := []string{fallbackQuery}
		if fallbackQuery != publicProbeQuery {
			queries = append(queries, publicProbeQuery)
		}
		for _, query := range queries {
			if result.OK || ctx.Err() != nil {
				break
			}
			var tracks []Track
			origin := "source_search"
			if slices.Contains(caps.Actions, "musicSearch") {
				search, stop := context.WithTimeout(ctx, 1500*time.Millisecond)
				matches, err := scriptSearch(search, box, p, query, 1, 1)
				stop()
				if err != nil {
					recordError(err, 0)
				}
				tracks = matches.Tracks
			}
			if len(tracks) == 0 && slices.Contains(Platforms, p) {
				origin = "catalog_search"
				search, stop := context.WithTimeout(ctx, 2*time.Second)
				matches, err := v.Network.Search(search, p, query, 1, 1)
				stop()
				if err != nil {
					recordError(err, 0)
				}
				tracks = matches.Tracks
			}
			if len(tracks) > 0 {
				check(ctx, tracks[0], origin)
			}
		}
	}
	if !result.OK && result.Error == "" {
		if err := ctx.Err(); err != nil {
			recordError(err, 0)
		} else {
			result.Error = "没有可用探活曲目"
		}
	}
	var catalog <-chan error
	if result.OK && hasReference {
		done := make(chan error, 1)
		catalog = done
		go func() {
			matches, err := v.Network.Search(ctx, p, referenceProbeQuery, 1, resolveCatalogLimit)
			if err == nil && !slices.ContainsFunc(matches.Tracks, func(t Track) bool { return t.ID == reference.ID }) {
				err = fmt.Errorf("前 %d 条目录结果未找到探活曲目 %s", resolveCatalogLimit, reference.ID)
			}
			done <- err
		}()
	}
	if lossless && result.OK {
		checked := 0
		for _, q := range candidates {
			if Quality(q) != "flac" && Quality(q) != "hires" {
				continue
			}
			if checked == 2 || ctx.Err() != nil {
				break
			}
			checked++
			audio, err := try(ctx, passing, q)
			result.Lossless = err == nil && audio.Format == "flac"
			if result.Lossless {
				result.LosslessError = ""
				break
			}
			if result.LosslessError == "" {
				if err != nil {
					result.LosslessError = err.Error()
				} else {
					result.LosslessError = "未返回 FLAC 音频"
				}
			}
		}
	}
	if catalog != nil {
		err := <-catalog
		ok := err == nil
		result.CatalogOK = &ok
		if err != nil {
			result.CatalogError = err.Error()
		}
	}
	return result
}

func (n Network) lyric(ctx context.Context, t Track) string {
	paths := map[string]string{
		"wy": "https://music.163.com/api/song/lyric?lv=1&kv=1&tv=-1&id=" + url.QueryEscape(field(t.Info, "id")),
		"kw": "https://www.kuwo.cn/newh5/singles/songinfoandlrc?musicId=" + url.QueryEscape(field(t.Info, "id")),
	}
	raw := paths[t.Platform]
	if raw == "" {
		return ""
	}
	req, err := http.NewRequestWithContext(ctx, "GET", raw, nil)
	if err != nil {
		return ""
	}
	response, err := n.Client().Do(req)
	if err != nil {
		return ""
	}
	defer response.Body.Close()
	if response.StatusCode != 200 {
		return ""
	}
	var v struct {
		LRC  struct{ Lyric string }
		Data struct {
			LRCLIST []struct {
				Time      string
				LineLyric string
			}
		}
	}
	if json.NewDecoder(io.LimitReader(response.Body, 512<<10)).Decode(&v) != nil {
		return ""
	}
	if len(v.LRC.Lyric) <= 128<<10 && v.LRC.Lyric != "" {
		return v.LRC.Lyric
	}
	var b strings.Builder
	for _, line := range v.Data.LRCLIST {
		var seconds float64
		if _, err := fmt.Sscan(line.Time, &seconds); err != nil {
			continue
		}
		fmt.Fprintf(&b, "[%02d:%05.2f]%s\n", int(seconds)/60, seconds-float64(int(seconds)/60*60), line.LineLyric)
		if b.Len() > 128<<10 {
			return ""
		}
	}
	return b.String()
}
