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
	BitrateKbps   int64  `json:"bitrate_kbps,omitempty"`
	Quality       string `json:"quality,omitempty"`
	Lossless      bool   `json:"lossless,omitempty"`
	Error         string `json:"error,omitempty"`
	LosslessError string `json:"lossless_error,omitempty"`
	ProbeTrack    string `json:"probe_track,omitempty"`
	ProbeOrigin   string `json:"probe_origin,omitempty"`
	CatalogOK     *bool  `json:"catalog_ok,omitempty"`
	CatalogError  string `json:"catalog_error,omitempty"`
	Skipped       bool   `json:"skipped,omitempty"`
	SkipReason    string `json:"skip_reason,omitempty"`
	RateLimited   bool   `json:"rate_limited,omitempty"`
	FailureKind   string `json:"failure_kind,omitempty"`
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

func skipPlatformProbe(platform string, caps proto.MusicPlatformCaps) bool {
	return platform == "local" || !slices.Contains(Platforms, platform) && !slices.Contains(caps.Actions, "musicSearch")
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
	if len(selected) == 0 {
		report.Summary = "音源未声明所选平台"
		return report
	}
	var ok []string
	directOnly, skipped, eligible := 0, 0, 0
	for _, platform := range keys {
		if !skipPlatformProbe(platform, box.caps[platform]) {
			eligible++
		}
	}
	pace := &probePace{}
	for _, platform := range selected {
		if skipPlatformProbe(platform, box.caps[platform]) {
			reason := "当前系统暂未内置该平台目录"
			if platform == "local" {
				reason = "本地文件平台无需联网探活"
			}
			report.Platforms[platform] = PlatformReport{Skipped: true, SkipReason: reason}
			skipped++
			continue
		}
		before := box.Logs()
		result := v.probe(ctx, box, platform, lossless, pace)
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
		if len(ok) == eligible {
			report.Status = "verified"
		}
	}
	report.Summary = fmt.Sprintf("%d/%d 平台可用", len(ok), len(selected)-skipped)
	if len(selected) == skipped {
		report.Summary = "没有可探活的平台"
	}
	if len(ok) > 0 {
		report.Summary += " (" + strings.Join(ok, ", ") + ")"
	}
	if directOnly > 0 {
		report.Summary += fmt.Sprintf(" · %d 个平台仅通过解析", directOnly)
	}
	if skipped > 0 {
		report.Summary += fmt.Sprintf(" · %d 个平台已跳过", skipped)
	}
	return report
}

type probePace struct {
	last, cooldownUntil time.Time
	paced               bool
}

func (p *probePace) wait(ctx context.Context) error {
	interval := 250 * time.Millisecond
	if p.paced {
		interval = 700 * time.Millisecond
	}
	delay := max(time.Until(p.last.Add(interval)), time.Until(p.cooldownUntil))
	if delay > 0 {
		timer := time.NewTimer(delay)
		defer timer.Stop()
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-timer.C:
		}
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	p.last = time.Now()
	return nil
}

func probeFailureKind(err error, status int) string {
	msg := strings.ToLower(err.Error())
	status = errorHTTPStatus(err, status)
	switch {
	case IsTrialAudio(err):
		return "trial"
	case rateLimitError(err, status):
		return "rate_limit"
	case status == 401 || status == 403 || status >= 500 ||
		hasAnyMarker(msg, "no such host", "nxdomain", "host has no addresses", "connection refused", "connection reset", "network is unreachable"):
		return "upstream"
	case hasAnyMarker(msg, "版权", "copyright", "下架", "歌曲不存在", "无此歌曲", "会员", "vip"):
		return "track"
	case errors.Is(err, context.DeadlineExceeded) || hasAnyMarker(msg, "deadline exceeded", "i/o timeout"):
		return "timeout"
	case platformFailure(err):
		return "script"
	default:
		return ""
	}
}

func (v Validator) probe(ctx context.Context, box *Sandbox, p string, lossless bool, pace *probePace) (result PlatformReport) {
	started := time.Now()
	defer func() { result.ElapsedMS = time.Since(started).Milliseconds() }()
	ctx, cancel := context.WithTimeout(ctx, 18*time.Second)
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
	var playback []string
	for _, quality := range []string{"320k", "128k"} {
		if i := slices.IndexFunc(candidates, func(q string) bool { return Quality(q) == quality }); i >= 0 {
			playback = append(playback, candidates[i])
		}
	}
	if len(playback) == 0 {
		first := candidates[0]
		if len(caps.Qualitys) > 0 {
			first = caps.Qualitys[0]
		}
		playback = append(playback, first)
	}
	attempt := func(ctx context.Context, track Track, q string) (Audio, AudioCheckResult, error) {
		if err := pace.wait(ctx); err != nil {
			return Audio{}, AudioCheckResult{}, err
		}
		ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		raw, err := musicURL(ctx, box, track, q)
		if err != nil {
			return Audio{}, AudioCheckResult{}, err
		}
		probe, stopProbe := context.WithTimeout(ctx, 8*time.Second)
		defer stopProbe()
		audio, err := v.Network.OpenAudio(probe, raw, p, true)
		if err == nil && audio.Size < 0 && audio.Status == http.StatusPartialContent {
			audio.Body.Close()
			audio, err = v.Network.OpenAudio(probe, raw, p, false)
		}
		if err != nil {
			return audio, AudioCheckResult{}, err
		}
		defer audio.Body.Close()
		if audio.Size >= 0 {
			check, err := validateCompleteAudio(audio, track, q)
			return audio, check, err
		}
		// With no size in the headers, a range prefix alone cannot prove
		// completeness. Read a bounded body, then use its measured size.
		const maxProbeBytes = 32 << 20
		n, readErr := io.Copy(io.Discard, io.LimitReader(audio.Body, maxProbeBytes))
		if readErr != nil {
			return audio, AudioCheckResult{}, readErr
		}
		check, err := ValidateAudioSize(audio.Format, n, track.DurationMS)
		if n < maxProbeBytes {
			audio.Size = n
		}
		return audio, check, err
	}
	retriedRateLimit := false
	try := func(ctx context.Context, track Track, q string) (Audio, AudioCheckResult, error) {
		audio, check, err := attempt(ctx, track, q)
		if !rateLimitError(err, audio.Status) {
			return audio, check, err
		}
		result.RateLimited = true
		shouldRetry := !retriedRateLimit
		retriedRateLimit = true
		pace.paced, pace.cooldownUntil = true, time.Now().Add(2200*time.Millisecond)
		if shouldRetry && ctx.Err() == nil {
			retry, retryCheck, retryErr := attempt(ctx, track, q)
			if rateLimitError(retryErr, retry.Status) {
				pace.cooldownUntil = time.Now().Add(2200 * time.Millisecond)
			}
			if !errors.Is(retryErr, context.DeadlineExceeded) && !errors.Is(retryErr, context.Canceled) {
				return retry, retryCheck, retryErr
			}
		}
		return audio, check, err
	}
	var passing Track
	var firstErr error
	isTimeout := func(err error) bool {
		var timeout interface{ Timeout() bool }
		return errors.As(err, &timeout) && timeout.Timeout()
	}
	recordError := func(err error, status int) {
		if firstErr == nil || IsTrialAudio(err) || (isTimeout(firstErr) && !isTimeout(err)) || rateLimitError(err, status) {
			firstErr, result.Error, result.HTTPStatus = err, err.Error(), status
			result.FailureKind = probeFailureKind(err, status)
		}
	}
	check := func(ctx context.Context, t Track, origin string) (skipFallback bool) {
		result.ProbeTrack, result.ProbeOrigin = t.ID, origin
		var previous string
		for _, q := range playback {
			if ctx.Err() != nil {
				break
			}
			audio, check, err := try(ctx, t, q)
			if err != nil {
				recordError(err, audio.Status)
				switch probeFailureKind(err, audio.Status) {
				case "upstream", "script", "rate_limit", "trial":
					return true
				case "track":
					return false
				}
				if previous == err.Error() && !errors.Is(err, errNoResult) && !isTimeout(err) {
					return true
				}
				previous = err.Error()
				continue
			}
			passing = t
			result.HTTPStatus = audio.Status
			result.OK, result.Error, result.Format, result.Size, result.Quality = true, "", audio.Format, audio.Size, check.quality(q)
			result.FailureKind = ""
			if audio.Size >= 0 {
				result.BitrateKbps = int64(check.BitrateKbps)
			}
			return false
		}
		return false
	}
	reference, hasReference := referenceTrack(p)
	var catalogErr error
	catalogChecked := false
	skipFallback := false
	if hasReference {
		if field(reference.Info, "albumId") == "" {
			// Only the matching catalog recording can supplement fixed IDs.
			lookup, stop := context.WithTimeout(ctx, 2*time.Second)
			reference, catalogErr = v.catalogProbe(lookup, reference)
			catalogChecked = catalogErr == nil || lookup.Err() == nil
			stop()
		}
		fixed, stop := context.WithTimeout(ctx, 12*time.Second)
		skipFallback = check(fixed, reference, "fixed")
		stop()
	}
	if !result.OK && !skipFallback && ctx.Err() == nil {
		queries := []string{publicProbeQuery}
		if !hasReference {
			queries = []string{referenceProbeQuery, publicProbeQuery}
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
			if len(tracks) > 0 && check(ctx, tracks[0], origin) {
				break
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
	if result.OK && hasReference && !catalogChecked {
		done := make(chan error, 1)
		catalog = done
		go func() {
			_, err := v.catalogProbe(ctx, reference)
			done <- err
		}()
	}
	if lossless && result.OK {
		checked := 0
		for _, q := range candidates {
			if qualityTier(q) != tierLossless {
				continue
			}
			if checked == 2 || ctx.Err() != nil {
				break
			}
			checked++
			audio, check, err := try(ctx, passing, q)
			result.Lossless = err == nil && check.IsLossless
			if result.Lossless {
				result.LosslessError = ""
				break
			}
			if result.LosslessError == "" {
				if err != nil {
					result.LosslessError = err.Error()
				} else {
					result.LosslessError = "未返回完整无损音频"
				}
			}
			if rateLimitError(err, audio.Status) {
				break
			}
		}
	}
	if catalog != nil {
		catalogErr = <-catalog
		catalogChecked = true
	}
	if result.OK && catalogChecked {
		ok := catalogErr == nil
		result.CatalogOK = &ok
		if catalogErr != nil {
			result.CatalogError = catalogErr.Error()
		}
	}
	return result
}

func (v Validator) catalogProbe(ctx context.Context, reference Track) (Track, error) {
	spec := probeSpecs[reference.Platform]
	matches, err := v.Network.Search(ctx, reference.Platform, spec.Query, 1, resolveCatalogLimit)
	if err != nil {
		return reference, err
	}
	for _, track := range matches.Tracks {
		if track.ID != reference.ID {
			continue
		}
		fields := maps.Clone(reference.Info)
		for key, value := range track.Info {
			if _, exists := fields[key]; !exists {
				fields[key] = value
			}
		}
		if enriched, ok := NewTrack(reference.Platform, fields); ok {
			return enriched, nil
		}
		return reference, nil
	}
	return reference, fmt.Errorf("前 %d 条目录结果未找到探活曲目 %s", resolveCatalogLimit, reference.ID)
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
