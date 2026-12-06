package musicsource

import (
	"context"
	"log/slog"
	"slices"
	"strings"
	"time"
)

const resolveCatalogLimit = 10

type catalogKey struct {
	sandbox  *Sandbox
	platform string
	keyword  string
}

type cachedCatalog struct {
	result  SearchResult
	err     error
	limit   int
	expires time.Time
}

func (r *Registry) cachedSearch(key catalogKey) (cachedCatalog, bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	item, ok := r.catalog[key]
	return item, ok && time.Now().Before(item.expires)
}

func (r *Registry) searchCatalog(ctx context.Context, sandbox *Sandbox, platform, keyword string, page, limit int) (SearchResult, error) {
	key := catalogKey{sandbox, platform, strings.ToLower(strings.TrimSpace(keyword))}
	if page == 1 {
		if cached, ok := r.cachedSearch(key); ok && (cached.err != nil || cached.limit >= limit) {
			result := cached.result
			result.Tracks = result.Tracks[:min(limit, len(result.Tracks))]
			return result, cached.err
		}
	}

	var result SearchResult
	var err error
	if sandbox == nil {
		result, err = r.network.Search(ctx, platform, keyword, page, limit)
	} else {
		start := time.Now()
		result, err = scriptSearch(ctx, sandbox, platform, keyword, page, limit)
		slog.Debug("music source search", "platform", platform, "elapsed_ms", time.Since(start).Milliseconds(), "tracks", len(result.Tracks), "error", err)
	}
	if page != 1 || ctx.Err() != nil {
		return result, err
	}

	now := time.Now()
	ttl := 2 * time.Minute
	if err != nil {
		ttl = 20 * time.Second
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.catalog == nil {
		r.catalog = make(map[catalogKey]cachedCatalog)
	}
	if old, ok := r.catalog[key]; ok && now.Before(old.expires) && old.err == nil && (err != nil || old.limit > limit) {
		return result, err
	}
	if _, exists := r.catalog[key]; !exists && len(r.catalog) >= 128 {
		var oldestKey catalogKey
		var oldest time.Time
		for k, item := range r.catalog {
			if oldest.IsZero() || item.expires.Before(oldest) {
				oldestKey, oldest = k, item.expires
			}
		}
		delete(r.catalog, oldestKey)
	}
	r.catalog[key] = cachedCatalog{result, err, limit, now.Add(ttl)}
	return result, err
}

func (r *Registry) matchingCatalog(ctx context.Context, sandbox *Sandbox, platform string, track Track) (SearchResult, error) {
	keyword := strings.TrimSpace(track.Artist + " " + track.Title)
	for _, query := range []string{track.catalogQuery, keyword} {
		if query == "" {
			continue
		}
		key := catalogKey{sandbox, platform, strings.ToLower(strings.TrimSpace(query))}
		cached, ok := r.cachedSearch(key)
		if !ok {
			continue
		}
		if slices.ContainsFunc(cached.result.Tracks, func(candidate Track) bool { return Matches(track, candidate) }) {
			return cached.result, nil
		}
		normalized := identity(query)
		if (normalized == identity(keyword) || normalized == identity(track.Title+track.Artist)) &&
			(cached.limit >= resolveCatalogLimit || cached.err != nil) {
			return cached.result, cached.err
		}
	}
	return r.searchCatalog(ctx, sandbox, platform, keyword, 1, resolveCatalogLimit)
}

func (r *Registry) PruneCatalog(now time.Time) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for key, item := range r.catalog {
		if !now.Before(item.expires) {
			delete(r.catalog, key)
		}
	}
	if len(r.catalog) == 0 {
		r.catalog = nil
	}
}
