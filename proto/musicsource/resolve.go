package musicsource

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io"
	"maps"
	"net"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"ghosthand/proto"
)

type sourcePlatform struct {
	sandbox  *Sandbox
	platform string
}

type healthRank int

const (
	healthy healthRank = iota
	unknown
	cooling
	unavailable
)

type platformHealth struct {
	rank    healthRank
	expires time.Time
}

func (r *Registry) recordHealth(key sourcePlatform, rank healthRank) {
	if !slices.Contains(key.sandbox.caps[key.platform].Actions, "musicUrl") {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.health == nil {
		r.health = make(map[sourcePlatform]platformHealth)
	}
	ttl := 10 * time.Minute
	if rank == cooling {
		ttl = 5 * time.Minute
	}
	r.health[key] = platformHealth{rank, time.Now().Add(ttl)}
}

func (r *Registry) healthSnapshot() map[sourcePlatform]platformHealth {
	r.mu.Lock()
	defer r.mu.Unlock()
	return maps.Clone(r.health)
}

func rankPlatform(health map[sourcePlatform]platformHealth, key sourcePlatform, now time.Time) healthRank {
	if value := health[key]; now.Before(value.expires) {
		return value.rank
	}
	return unknown
}

func (r *Registry) platformAvailability(p, quality string, health map[sourcePlatform]platformHealth) (healthRank, []string) {
	best := unavailable
	available := map[string]bool{}
	now := time.Now()
	for _, e := range r.entries {
		caps := e.sandbox.caps[p]
		if !slices.Contains(caps.Actions, "musicUrl") {
			continue
		}
		rank := rankPlatform(health, sourcePlatform{e.sandbox, p}, now)
		if quality == "" || len(QualityFallback(quality, caps.Qualitys)) > 0 {
			best = min(best, rank)
		}
		if rank == cooling {
			continue
		}
		declared := caps.Qualitys
		if len(declared) == 0 {
			declared = qualities
		}
		for _, q := range declared {
			available[Quality(q)] = true
		}
	}
	out := make([]string, 0, len(available))
	for _, q := range qualities {
		if available[q] {
			out = append(out, q)
		}
	}
	return best, out
}

type resolveTarget struct {
	sourcePlatform
	id        string
	name      string
	rank      healthRank
	qualities []string
	direct    bool
}

// PlaybackChoice identifies the stream selection independently of its display name.
type PlaybackChoice struct {
	SourceID string
	TrackID  string
	Quality  string
}

func (r *Registry) resolveTargets(track Track, quality string) []resolveTarget {
	health, now := r.healthSnapshot(), time.Now()
	var targets []resolveTarget
	for _, e := range r.entries {
		platforms := slices.Sorted(maps.Keys(e.sandbox.caps))
		for _, p := range platforms {
			caps := e.sandbox.caps[p]
			if !slices.Contains(caps.Actions, "musicUrl") {
				continue
			}
			if names := QualityFallback(quality, caps.Qualitys); len(names) != 0 {
				key := sourcePlatform{e.sandbox, p}
				targets = append(targets, resolveTarget{key, e.item.ID, e.item.Name, rankPlatform(health, key, now), names, p == track.Platform})
			}
		}
	}
	slices.SortStableFunc(targets, func(a, b resolveTarget) int {
		if a.rank == b.rank && a.direct != b.direct {
			if a.direct {
				return -1
			}
			return 1
		}
		return cmp.Compare(a.rank, b.rank)
	})
	return targets
}

type catalogReply struct {
	result SearchResult
	err    error
}

func (r *Registry) searchAlternates(ctx context.Context, track Track, targets []resolveTarget) map[string]chan catalogReply {
	results := make(map[string]chan catalogReply)
	for _, target := range targets {
		p := target.platform
		if target.direct || results[p] != nil || !slices.Contains(Platforms, p) {
			continue
		}
		reply := make(chan catalogReply, 1)
		results[p] = reply
		go func() {
			result, err := r.matchingCatalog(ctx, nil, p, track)
			reply <- catalogReply{result, err}
			close(reply)
		}()
	}
	return results
}

func (r *Registry) Resolve(parent context.Context, track Track, quality string, rejected ...PlaybackChoice) (Resolved, error) {
	if len(r.entries) == 0 {
		return Resolved{}, errors.New(string(proto.ErrMusicNoSource))
	}
	ctx, cancel := context.WithTimeout(parent, 120*time.Second)
	defer cancel()
	targets := r.resolveTargets(track, quality)
	failures := make(resolveFailures)
	var pending map[string]chan catalogReply
	catalogs := make(map[string]catalogReply)
	for _, target := range targets {
		if ctx.Err() != nil {
			break
		}
		if target.direct {
			result, _ := r.tryTrack(ctx, parent, target, track, failures, rejected)
			if result.Audio.Body != nil {
				return result, nil
			}
			continue
		}
		if pending == nil {
			pending = r.searchAlternates(ctx, track, targets)
		}
		reply, ok := catalogs[target.platform]
		if !ok && pending[target.platform] != nil {
			select {
			case reply = <-pending[target.platform]:
				catalogs[target.platform] = reply
			case <-ctx.Done():
				return Resolved{}, failures.err(ctx.Err())
			}
		}
		result := r.tryAlternates(ctx, parent, target, track, reply, failures, rejected)
		if result.Audio.Body != nil {
			return result, nil
		}
	}
	return Resolved{}, failures.err(ctx.Err())
}

func (r *Registry) tryAlternates(ctx, parent context.Context, target resolveTarget, track Track, catalog catalogReply, failures resolveFailures, rejected []PlaybackChoice) Resolved {
	p := target.platform
	seen := map[string]bool{}
	try := func(catalog catalogReply, label string) (Resolved, bool) {
		if catalog.err != nil && ctx.Err() == nil {
			message := strings.TrimPrefix(catalog.err.Error(), p+" search ")
			failures.add(p, label+": "+message, false)
		}
		for _, candidate := range catalog.result.Tracks {
			if ctx.Err() != nil {
				break
			}
			if seen[candidate.ID] || !Matches(track, candidate) {
				continue
			}
			seen[candidate.ID] = true
			if result, stopped := r.tryTrack(ctx, parent, target, candidate, failures, rejected); result.Audio.Body != nil || stopped {
				return result, true
			}
		}
		return Resolved{}, false
	}
	if result, stopped := try(catalog, "catalog search"); stopped {
		return result
	}
	for _, e := range r.entries {
		if ctx.Err() != nil {
			break
		}
		if !slices.Contains(e.sandbox.caps[p].Actions, "musicSearch") {
			continue
		}
		search, cancel := context.WithTimeout(ctx, 3*time.Second)
		result, err := r.matchingCatalog(search, e.sandbox, p, track)
		cancel()
		if resolved, stopped := try(catalogReply{result, err}, "source search"); stopped {
			return resolved
		}
	}
	if len(seen) == 0 && ctx.Err() == nil && len(failures[p]) == 0 {
		failures.add(p, "no matching track in catalog", false)
	}
	return Resolved{}
}

func (r *Registry) tryTrack(ctx, parent context.Context, target resolveTarget, track Track, failures resolveFailures, rejected []PlaybackChoice) (Resolved, bool) {
	empty := 0
	for _, q := range target.qualities {
		if ctx.Err() != nil {
			break
		}
		actual := Quality(q)
		choice := PlaybackChoice{SourceID: target.id, TrackID: track.ID, Quality: actual}
		if slices.Contains(rejected, choice) {
			continue
		}
		raw, err := musicURL(ctx, target.sandbox, track, q)
		var audio Audio
		if err == nil {
			audio, err = r.openResolvedAudio(ctx, parent, raw, track.Platform)
			if err == nil && (actual == "hires" || actual == "flac") && (audio.Format == "mp3" || audio.Format == "aac") {
				audio.Body.Close()
				err = fmt.Errorf("source returned %s for lossless request", strings.ToUpper(audio.Format))
			}
		}
		if ctx.Err() != nil {
			if err == nil {
				audio.Body.Close()
			}
			break
		}
		if err == nil {
			r.recordHealth(target.sourcePlatform, healthy)
			return Resolved{Track: track, Source: target.name, Quality: actual, Audio: audio, Choice: choice, network: r.network, sandbox: target.sandbox}, false
		}
		if errors.Is(err, errNoResult) {
			empty++
		} else {
			empty = 0
		}
		stop := empty >= 2 || platformFailure(err)
		failures.add(track.Platform, err.Error(), stop)
		if stop {
			r.recordHealth(target.sourcePlatform, cooling)
			return Resolved{}, true
		}
	}
	return Resolved{}, false
}

func platformFailure(err error) bool {
	var scriptErr scriptException
	var netErr net.Error
	if errors.As(err, &scriptErr) || errors.As(err, &netErr) {
		return true
	}
	// JavaScript can propagate native request errors as strings.
	message := strings.ToLower(err.Error())
	for _, marker := range []string{
		"typeerror:", "referenceerror:", "syntaxerror:", "rangeerror:", "maximum script call stack",
		"no such host", "could not connect", "connection refused", "connection reset", "network is unreachable",
		"temporary failure in name resolution", "host has no addresses", "i/o timeout", "context deadline exceeded",
	} {
		if strings.Contains(message, marker) {
			return true
		}
	}
	return false
}

type resolvedBody struct {
	io.ReadCloser
	cancel context.CancelFunc
}

func (b resolvedBody) Close() error {
	b.cancel()
	return b.ReadCloser.Close()
}

func (r *Registry) openResolvedAudio(ctx, parent context.Context, url, platform string) (Audio, error) {
	// The resolve budget covers opening the response and reading its audio header.
	// The caller's context controls the stream after that.
	probe, stopProbe := context.WithTimeout(ctx, 12*time.Second)
	defer stopProbe()
	stream, cancel := context.WithCancel(parent)
	detach := context.AfterFunc(probe, cancel)
	audio, err := r.network.OpenAudio(stream, url, platform, false)
	detach()
	if probe.Err() != nil {
		err = probe.Err()
	}
	if err != nil {
		if audio.Body != nil {
			audio.Body.Close()
		}
		cancel()
		return Audio{}, err
	}
	audio.Body = resolvedBody{audio.Body, cancel}
	return audio, nil
}

type resolveFailures map[string][]string

func (f resolveFailures) add(platform, message string, primary bool) {
	message = truncateUTF8(strings.Join(strings.Fields(message), " "), 160)
	reasons := f[platform]
	if i := slices.Index(reasons, message); i >= 0 {
		if !primary || i == 0 {
			return
		}
		reasons = slices.Delete(reasons, i, i+1)
	}
	if primary {
		reasons = append([]string{message}, reasons...)
	} else {
		reasons = append(reasons, message)
	}
	f[platform] = reasons[:min(2, len(reasons))]
}

func (f resolveFailures) err(cause error) error {
	const maxLength = 1024
	prefix := string(proto.ErrMusicResolveFailed)
	var suffix string
	switch cause {
	case context.Canceled:
		suffix = "cancelled"
	case context.DeadlineExceeded:
		suffix = "timeout"
	}
	if suffix != "" {
		prefix += ": " + suffix
	}
	var messages []string
	for _, p := range slices.Sorted(maps.Keys(f)) {
		messages = append(messages, p+": "+truncateUTF8(strings.Join(f[p], " / "), 160))
	}
	if len(messages) == 0 && cause == nil {
		messages = append(messages, "no compatible platform or quality")
	}
	if cause != nil {
		remaining := maxLength - len(prefix) - len(cause.Error()) - 4
		detail := truncateUTF8(strings.Join(messages, "; "), remaining)
		if detail != "" {
			prefix += ": " + detail
		}
		return fmt.Errorf("%s: %w", prefix, cause)
	}
	return errors.New(truncateUTF8(prefix+": "+strings.Join(messages, "; "), maxLength))
}

func truncateUTF8(message string, limit int) string {
	if len(message) <= limit {
		return message
	}
	cut := limit - len("…")
	for cut > 0 && !utf8.RuneStart(message[cut]) {
		cut--
	}
	return message[:cut] + "…"
}
