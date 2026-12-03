package musicsource

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"sync"
	"time"

	"ghosthand/proto"
)

type entry struct {
	item    proto.MusicSourceItem
	sandbox *Sandbox
}
type Registry struct {
	network Network
	entries []entry
}
type Manager struct {
	mu     sync.Mutex
	active *generation
}
type generation struct {
	registry *Registry
	readers  int
	retired  bool
}

func (m *Manager) Acquire() (*Registry, func()) {
	m.mu.Lock()
	g := m.active
	if g != nil {
		g.readers++
	}
	m.mu.Unlock()
	if g == nil {
		return &Registry{}, func() {}
	}
	return g.registry, func() {
		m.mu.Lock()
		g.readers--
		closeNow := g.readers == 0 && g.retired
		m.mu.Unlock()
		if closeNow {
			g.registry.Close()
		}
	}
}
func (m *Manager) Swap(r *Registry) {
	m.mu.Lock()
	old := m.active
	m.active = &generation{registry: r}
	closeNow := false
	if old != nil {
		old.retired = true
		closeNow = old.readers == 0
	}
	m.mu.Unlock()
	if closeNow {
		old.registry.Close()
	}
}

func Build(ctx context.Context, items []proto.MusicSourceItem, env string, network Network) (*Registry, []proto.LoadedMusicSourceStatus) {
	if len(items)>proto.MaxMusicSources{
		statuses:=make([]proto.LoadedMusicSourceStatus,len(items))
		for i,item:=range items{
			statuses[i]=proto.LoadedMusicSourceStatus{ID:item.ID,Name:item.Name,SHA256:item.SHA256,State:"failed",Error:fmt.Sprintf("source bundle exceeds %d items",proto.MaxMusicSources)}
		}
		return &Registry{network:network},statuses
	}
	ordered := slices.Clone(items)
	slices.SortFunc(ordered, func(a, b proto.MusicSourceItem) int {
		return cmp.Or(cmp.Compare(a.Priority, b.Priority), cmp.Compare(a.ID, b.ID))
	})
	registry := &Registry{network: network}
	results := make([]proto.LoadedMusicSourceStatus, len(ordered))
	boxes := make([]*Sandbox, len(ordered))
	var wg sync.WaitGroup
	for i, item := range ordered {
		wg.Add(1)
		go func() {
			defer wg.Done()
			start := time.Now()
			s, err := NewSandbox(ctx, item.Script, env, network)
			status := proto.LoadedMusicSourceStatus{ID: item.ID, Name: item.Name, SHA256: item.SHA256, State: "failed", InitMs: time.Since(start).Milliseconds()}
			switch {
			case err != nil:
				status.Error = err.Error()
			case s.caps == nil:
				status.State = "deprecated"
				status.UpdateAlert = s.alert
			case s.handler == nil:
				status.Error = "script did not register a request handler"
			default:
				status.State = "loaded"
				status.Sources = s.caps
				status.UpdateAlert = s.alert
				boxes[i] = s
			}
			if boxes[i] == nil && s != nil {
				s.Close()
			}
			results[i] = status
		}()
	}
	wg.Wait()
	for i, s := range boxes {
		if s != nil {
			registry.entries = append(registry.entries, entry{ordered[i], s})
			go s.keepTimers()
		}
	}
	return registry, results
}
func (r *Registry) Close() {
	for _, e := range r.entries {
		e.sandbox.Close()
	}
}
func (r *Registry) Names() []string {
	names := []string{}
	for _, e := range r.entries {
		names = append(names, e.item.Name)
	}
	return names
}

func (r *Registry) Search(ctx context.Context, keyword, platform string, page, limit int) SearchResult {
	var jobs []func(context.Context) SearchResult
	for _, p := range Platforms {
		if platform == "all" || platform == p {
			jobs = append(jobs, func(ctx context.Context) SearchResult {
				res, _ := r.network.Search(ctx, p, keyword, page, limit)
				return res
			})
		}
	}
	for _, e := range r.entries {
		for _, p := range slices.Sorted(maps.Keys(e.sandbox.caps)) {
			if (platform == "all" || platform == p) && slices.Contains(e.sandbox.caps[p].Actions, "musicSearch") {
				jobs = append(jobs, func(ctx context.Context) SearchResult {
					result, _ := scriptSearch(ctx, e.sandbox, p, keyword, page, limit)
					return result
				})
			}
		}
	}
	groups := searchConcurrent(ctx, jobs)
	out := SearchResult{Tracks: []Track{}}
	seen := map[string]bool{}
	normalized := identity(keyword)
	var candidates []Track
	for _, group := range groups {
		out.Total += group.Total
		for _, t := range group.Tracks {
			if seen[t.ID] {
				continue
			}
			seen[t.ID] = true
			for _, q := range qualities {
				for _, e := range r.entries {
					if c := e.sandbox.caps[t.Platform]; slices.Contains(c.Actions, "musicUrl") && (len(c.Qualitys) == 0 || slices.ContainsFunc(c.Qualitys, func(k string) bool { return Quality(k) == q })) {
						t.AvailableQualities = append(t.AvailableQualities, q)
						break
					}
				}
			}
			if t.AvailableQualities == nil {
				t.AvailableQualities = []string{}
			}
			candidates = append(candidates, t)
		}
	}
	score := func(t Track) int {
		title, artist := identity(t.Title), identity(t.Artist)
		if normalized == title+artist || normalized == artist+title {
			return 0
		}
		if normalized == title {
			return 1
		}
		if strings.Contains(normalized, title) && artist != "" && strings.Contains(normalized, artist) {
			return 2
		}
		return 3
	}
	slices.SortStableFunc(candidates, func(a, b Track) int { return cmp.Compare(score(a), score(b)) })
	out.Tracks = append(out.Tracks, candidates[:min(limit, len(candidates))]...)
	return out
}
func scriptSearch(ctx context.Context, s *Sandbox, p, k string, page, limit int) (SearchResult, error) {
	var value any
	if err := s.Call(ctx, p, "musicSearch", map[string]any{"keyword": k, "page": page, "limit": limit, "pagesize": limit}, &value); err != nil {
		return SearchResult{}, err
	}
	return decodeSearch(p, value, limit), nil
}

type Resolved struct {
	Track   Track
	Source  string
	Quality string
	Audio   Audio
	network Network
	sandbox *Sandbox
}

func (resolved Resolved) Lyrics(ctx context.Context) string {
	if resolved.sandbox != nil {
		var v any
		if resolved.sandbox.Call(ctx, resolved.Track.Platform, "lyric", map[string]any{"musicInfo": resolved.Track.Info}, &v) == nil {
			text := scalar(v)
			if m, ok := v.(map[string]any); ok {
				text = field(m, "lyric", "lrc")
				if len(field(m, "tlyric")) > 128<<10 || len(field(m, "rlyric")) > 128<<10 {
					text = ""
				}
			}
			if text != "" && len(text) <= 128<<10 {
				return text
			}
		}
	}
	return resolved.network.lyric(ctx, resolved.Track)
}
func (resolved Resolved) Picture(ctx context.Context) string {
	raw := resolved.Track.Picture
	if resolved.sandbox != nil && slices.Contains(resolved.sandbox.caps[resolved.Track.Platform].Actions, "pic") {
		var link string
		if resolved.sandbox.Call(ctx, resolved.Track.Platform, "pic", map[string]any{"musicInfo": resolved.Track.Info}, &link) == nil {
			if _, err := HTTPURL(link); err == nil {
				return link
			}
		}
	}
	if _, err := HTTPURL(raw); err == nil {
		return raw
	}
	return ""
}

func (r *Registry) Resolve(ctx context.Context, track Track, quality string, skipSources ...string) (Resolved, error) {
	if len(r.entries) == 0 {
		return Resolved{}, errors.New(string(proto.ErrMusicNoSource))
	}
	var latest error
	resolve := func(t Track) (Resolved, bool) {
		for _, e := range r.entries {
			if slices.Contains(skipSources, e.item.Name) {
				continue
			}
			c := e.sandbox.caps[t.Platform]
			if !slices.Contains(c.Actions, "musicUrl") {
				continue
			}
			for _, q := range QualityFallback(quality, c.Qualitys) {
				if ctx.Err() != nil {
					return Resolved{}, false
				}
				raw, err := musicURL(ctx, e.sandbox, t, q)
				if err != nil {
					latest = err
					continue
				}
				audio, err := r.network.OpenAudio(ctx, raw, t.Platform, false)
				if err != nil {
					latest = err
					continue
				}
				actual := Quality(q)
				if (actual == "hires" || actual == "flac") && audio.Format == "mp3" {
					audio.Body.Close()
					latest = errors.New("source returned MP3 for lossless request")
					continue
				}
				return Resolved{Track: t, Source: e.item.Name, Quality: actual, Audio: audio, network: r.network, sandbox: e.sandbox}, true
			}
		}
		return Resolved{}, false
	}
	if result, ok := resolve(track); ok {
		return result, nil
	}
	search := r.Search(ctx, track.Artist+" "+track.Title, "all", 1, 30)
	for _, alt := range search.Tracks {
		if alt.Platform != track.Platform && Matches(track, alt) {
			if result, ok := resolve(alt); ok {
				return result, nil
			}
		}
	}
	if latest == nil {
		latest = errors.New("no compatible platform or quality")
	}
	return Resolved{}, fmt.Errorf("%s: %w", proto.ErrMusicResolveFailed, latest)
}
func musicURL(ctx context.Context, s *Sandbox, t Track, quality string) (string, error) {
	var raw string
	err := s.Call(ctx, t.Platform, "musicUrl", map[string]any{"type": quality, "musicInfo": t.Info}, &raw)
	if err == nil {
		_, err = HTTPURL(raw)
	}
	return raw, err
}
