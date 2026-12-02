package musicsource

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"maps"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"sync"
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
type Validator struct{ Network Network }

func (v Validator) Verify(ctx context.Context, script string, platforms []string, lossless bool) Report {
	report := Report{Status: "failed", Stage: 1}
	program, err := compile(script)
	if err != nil {
		report.Summary = err.Error()
		return report
	}
	report.Stage = 2
	started := time.Now()
	box, err := initialize(ctx, program, script, "desktop", v.Network, true)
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
	results := make([]PlatformReport, len(selected))
	probeLogs:=make([][]string,len(selected))
	slots := make(chan struct{}, 5)
	var wg sync.WaitGroup
	for i, p := range selected {
		wg.Add(1)
		go func() {
			defer wg.Done()
			select {
			case <-ctx.Done():
				results[i].Error = ctx.Err().Error()
				return
			case slots <- struct{}{}:
			}
			defer func() { <-slots }()
			// Reuse the initial VM for one platform. Other probes need independent VMs
			// because a script handler can block awaiting its own asynchronous request.
			probe:=box
			before:=len(report.Logs)
			if i!=0 {
				var err error
				probe,err=initialize(ctx,program,script,"desktop",v.Network,true)
				defer probe.Close()
				if err!=nil{
					results[i].Error=err.Error()
					probeLogs[i]=probe.Logs()
					return
				}
				before=0
			}
			results[i]=v.probe(ctx,probe,p,lossless)
			logs:=probe.Logs()
			if before>0{
				// The production log ring can overwrite initialization entries.
				overlap:=min(before,len(logs))
				for overlap>0&&!slices.Equal(report.Logs[before-overlap:],logs[:overlap]){overlap--}
				logs=logs[overlap:]
			}
			probeLogs[i]=logs
		}()
	}
	wg.Wait()
	var ok []string
	for i, p := range selected {
		report.Platforms[p] = results[i]
		for _,entry:=range probeLogs[i]{report.Logs=append(report.Logs,"["+p+"] "+entry)}
		if results[i].OK {
			ok = append(ok, p)
		}
	}
	if len(ok) > 0 {
		report.Status = "partial"
		if len(ok) == len(keys) {
			report.Status = "verified"
		}
	}
	report.Summary = fmt.Sprintf("%d/%d 平台可用", len(ok), len(selected))
	if len(ok) > 0 {
		report.Summary += " (" + strings.Join(ok, ", ") + ")"
	}
	return report
}

func (v Validator) probe(ctx context.Context, box *Sandbox, p string, lossless bool) (result PlatformReport) {
	started := time.Now()
	defer func() { result.ElapsedMS = time.Since(started).Milliseconds() }()
	ctx, cancel := context.WithTimeout(ctx, 12*time.Second)
	defer cancel()
	caps := box.caps[p]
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
	check := func(ctx context.Context, t Track, origin string) bool {
		result.ProbeTrack, result.ProbeOrigin = t.ID, origin
		for i := len(candidates) - 1; i >= 0 && ctx.Err() == nil; i-- {
			q := candidates[i]
			audio, err := try(ctx, t, q)
			result.HTTPStatus = audio.Status
			if err != nil {
				result.Error = err.Error()
				continue
			}
			passing = t
			result.OK, result.Error, result.Format, result.Size, result.Quality = true, "", audio.Format, audio.Size, Quality(q)
			return true
		}
		return false
	}
	if t, ok := referenceTrack(p); ok {
		// Reserve part of the platform deadline for a catalog fallback.
		fixed, stop := context.WithTimeout(ctx, 7*time.Second)
		check(fixed, t, "fixed")
		stop()
	}
	if !result.OK && ctx.Err() == nil && slices.Contains(caps.Actions, "musicSearch") {
		tracks := scriptSearch(ctx, box, p, "周杰伦 晴天", 1, 3).Tracks
		for _, t := range tracks {
			if check(ctx, t, "source_search") {
				break
			}
		}
	}
	if !result.OK && ctx.Err() == nil && slices.Contains(Platforms, p) {
		matches, err := v.Network.Search(ctx, p, "周杰伦 晴天", 1, 3)
		if err == nil {
			for _, t := range matches.Tracks {
				if check(ctx, t, "catalog_search") {
					break
				}
			}
		} else if result.Error == "" {
			result.Error = err.Error()
		}
	}
	if !result.OK && result.Error == "" {
		result.Error = "没有可用探活曲目"
	}
	if lossless && result.OK {
		for _, q := range candidates {
			if Quality(q) != "flac" && Quality(q) != "hires" {
				continue
			}
			audio, err := try(ctx, passing, q)
			result.Lossless=err==nil&&audio.Format=="flac"
			if result.Lossless{result.LosslessError="";break}
			if err!=nil{result.LosslessError=err.Error()}else{result.LosslessError="未返回 FLAC 音频"}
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
