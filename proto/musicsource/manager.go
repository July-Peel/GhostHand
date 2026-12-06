package musicsource

import (
	"cmp"
	"context"
	"fmt"
	"log/slog"
	"maps"
	"runtime"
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
	mu      sync.Mutex
	health  map[sourcePlatform]platformHealth
	catalog map[catalogKey]cachedCatalog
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
	return g.registry, sync.OnceFunc(func() {
		m.mu.Lock()
		g.readers--
		closeNow := g.readers == 0 && g.retired
		m.mu.Unlock()
		if closeNow {
			g.registry.Close()
		}
	})
}
func (m *Manager) Swap(r *Registry) {
	m.mu.Lock()
	old := m.active
	m.active = nil
	if r != nil {
		m.active = &generation{registry: r}
	}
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

func (m *Manager) Evict() { m.Swap(nil) }

func (m *Manager) Loaded() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.active == nil {
		return 0
	}
	return len(m.active.registry.entries)
}

func Build(ctx context.Context, items []proto.MusicSourceItem, env string, network Network) (*Registry, []proto.LoadedMusicSourceStatus) {
	if len(items) > proto.MaxMusicSources {
		statuses := make([]proto.LoadedMusicSourceStatus, len(items))
		for i, item := range items {
			statuses[i] = proto.LoadedMusicSourceStatus{ID: item.ID, Name: item.Name, SHA256: item.SHA256, State: "failed", Error: fmt.Sprintf("source bundle exceeds %d items", proto.MaxMusicSources)}
		}
		return &Registry{network: network}, statuses
	}
	ordered := slices.Clone(items)
	slices.SortFunc(ordered, func(a, b proto.MusicSourceItem) int {
		return cmp.Or(cmp.Compare(a.Priority, b.Priority), cmp.Compare(a.ID, b.ID))
	})
	registry := &Registry{network: network}
	results := make([]proto.LoadedMusicSourceStatus, len(ordered))
	boxes := make([]*Sandbox, len(ordered))
	var wg sync.WaitGroup
	workers := min(2, runtime.NumCPU(), len(ordered))
	for worker := 0; worker < workers; worker++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := worker; i < len(ordered); i += workers {
				item := ordered[i]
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
			}
		}()
	}
	wg.Wait()
	for i, s := range boxes {
		if s != nil {
			item := ordered[i]
			item.Script = ""
			registry.entries = append(registry.entries, entry{item, s})
			for _, platform := range ordered[i].VerifiedPlatforms {
				registry.recordHealth(sourcePlatform{s, platform}, healthy)
			}
			for _, platform := range ordered[i].FailedPlatforms {
				registry.recordHealth(sourcePlatform{s, platform}, cooling)
			}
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
	return r.search(ctx, keyword, platform, page, limit, "")
}

// FindTrack uses the same relevance ranking as Search and breaks ties using the
// sources which can serve the requested quality or one of its fallbacks.
func (r *Registry) FindTrack(ctx context.Context, keyword, quality string) (Track, bool) {
	result := r.search(ctx, keyword, "all", 1, resolveCatalogLimit, quality)
	if len(result.Tracks) == 0 {
		return Track{}, false
	}
	return result.Tracks[0], true
}

func (r *Registry) search(ctx context.Context, keyword, platform string, page, limit int, quality string) SearchResult {
	started := time.Now()
	out := SearchResult{Tracks: []Track{}}
	if limit <= 0 {
		return out
	}
	var jobs []func(context.Context) SearchResult
	for _, p := range Platforms {
		if platform == "all" || platform == p {
			jobs = append(jobs, func(ctx context.Context) SearchResult {
				res, _ := r.searchCatalog(ctx, nil, p, keyword, page, limit)
				return res
			})
		}
	}
	for _, e := range r.entries {
		for _, p := range slices.Sorted(maps.Keys(e.sandbox.caps)) {
			if (platform == "all" || platform == p) && slices.Contains(e.sandbox.caps[p].Actions, "musicSearch") {
				jobs = append(jobs, func(ctx context.Context) SearchResult {
					result, _ := r.searchCatalog(ctx, e.sandbox, p, keyword, page, limit)
					return result
				})
			}
		}
	}
	search, cancel := context.WithTimeout(ctx, 8*time.Second)
	defer cancel()
	groups := searchConcurrent(search, jobs)
	seen := map[string]bool{}
	normalized := identity(keyword)
	ranks := map[string]healthRank{}
	available := map[string][]string{}
	health := r.healthSnapshot()
	candidates := []Track{}
	for _, group := range groups {
		out.Total += group.Total
		for _, t := range group.Tracks {
			if seen[t.ID] {
				continue
			}
			seen[t.ID] = true
			if _, ok := ranks[t.Platform]; !ok {
				ranks[t.Platform], available[t.Platform] = r.platformAvailability(t.Platform, quality, health)
			}
			t.AvailableQualities = available[t.Platform]
			t.catalogQuery = keyword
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
	slices.SortStableFunc(candidates, func(a, b Track) int {
		return cmp.Or(cmp.Compare(score(a), score(b)), cmp.Compare(ranks[a.Platform], ranks[b.Platform]))
	})
	out.Tracks = reservePlatforms(candidates, limit)
	slog.Debug("music search completed", "platform", platform, "elapsed_ms", time.Since(started).Milliseconds(), "tracks", len(out.Tracks))
	return out
}

func reservePlatforms(tracks []Track, limit int) []Track {
	if len(tracks) <= limit {
		return tracks
	}
	platforms := map[string]bool{}
	selected := make([]bool, len(tracks))
	remaining := limit
	for i, track := range tracks {
		if !platforms[track.Platform] {
			platforms[track.Platform] = true
			selected[i] = true
			remaining--
			if remaining == 0 {
				break
			}
		}
	}
	out := make([]Track, 0, limit)
	for i, track := range tracks {
		if selected[i] || remaining > 0 {
			out = append(out, track)
			if !selected[i] {
				remaining--
			}
		}
	}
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
	Choice  PlaybackChoice
	network Network
	sandbox *Sandbox
}

func (resolved Resolved) Lyrics(ctx context.Context) string {
	if resolved.sandbox != nil {
		var v any
		if resolved.sandbox.Call(ctx, resolved.Track.Platform, "lyric", map[string]any{"musicInfo": cloneMusicInfo(resolved.Track.Info)}, &v) == nil {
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
		if resolved.sandbox.Call(ctx, resolved.Track.Platform, "pic", map[string]any{"musicInfo": cloneMusicInfo(resolved.Track.Info)}, &link) == nil {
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

func musicURL(ctx context.Context, s *Sandbox, t Track, quality string) (string, error) {
	var raw string
	err := s.Call(ctx, t.Platform, "musicUrl", map[string]any{"type": quality, "musicInfo": cloneMusicInfo(t.Info)}, &raw)
	if err == nil {
		if strings.TrimSpace(raw) == "" {
			return "", errNoResult
		}
		_, err = HTTPURL(raw)
	}
	return raw, err
}

// Keep cached catalog metadata separate from objects that scripts can mutate.
func cloneMusicInfo(value any) any {
	switch value := value.(type) {
	case map[string]any:
		cloned := make(map[string]any, len(value))
		for key, field := range value {
			cloned[key] = cloneMusicInfo(field)
		}
		return cloned
	case []any:
		cloned := make([]any, len(value))
		for i, field := range value {
			cloned[i] = cloneMusicInfo(field)
		}
		return cloned
	default:
		return value
	}
}
