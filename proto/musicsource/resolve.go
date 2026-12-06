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
	rank       healthRank
	expires    time.Time
	trialSong  string
	trialUntil time.Time
}

func (r *Registry) recordHealth(key sourcePlatform, rank healthRank) {
	if rank == cooling {
		r.coolTarget(key, 5*time.Minute)
		return
	}
	r.setHealth(key, rank, 10*time.Minute)
}

func (r *Registry) coolTarget(key sourcePlatform, ttl time.Duration) {
	r.setHealth(key, cooling, ttl)
}

func (r *Registry) setHealth(key sourcePlatform, rank healthRank, ttl time.Duration) {
	if !slices.Contains(key.sandbox.caps[key.platform].Actions, "musicUrl") {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.health == nil {
		r.health = make(map[sourcePlatform]platformHealth)
	}
	r.health[key] = platformHealth{rank: rank, expires: time.Now().Add(ttl)}
}

func trialSongKey(track Track) string {
	names := artists(track.Artist)
	slices.Sort(names)
	return coreTitle(track.Title) + "|" + strings.Join(names, "/") + "|" + track.VersionTag
}

func (r *Registry) recordTrial(key sourcePlatform, song string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.health == nil {
		r.health = make(map[sourcePlatform]platformHealth)
	}
	now := time.Now()
	state := r.health[key]
	if state.trialSong != "" && state.trialSong != song && now.Before(state.trialUntil) {
		until := now.Add(2 * time.Minute)
		if state.rank != cooling || state.expires.Before(until) {
			state.rank, state.expires = cooling, until
		}
	} else if state.rank == healthy {
		state.rank, state.expires = unknown, time.Time{}
	}
	state.trialSong, state.trialUntil = song, now.Add(10*time.Minute)
	r.health[key] = state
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
	Platform string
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

const (
	resolveTotalTimeout     = 75 * time.Second
	resolveURLTimeout       = 8 * time.Second
	resolveAudioOpenTimeout = 8 * time.Second
	resolveTargetBudget     = 16 * time.Second
	resolveAltSearchTimeout = 4 * time.Second
)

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
			search, cancel := context.WithTimeout(ctx, resolveAltSearchTimeout)
			defer cancel()
			result, err := r.matchingCatalog(search, nil, p, track)
			reply <- catalogReply{result, err}
		}()
	}
	return results
}

type targetAttempts struct {
	spent          time.Duration
	stopped        bool
	previous       string
	previousChoice PlaybackChoice
	losslessTried  []string
	tracks         []Track
	lookupDone     bool
	scriptLookup   bool
}

type fallbackAudio struct {
	target resolveTarget
	track  Track
	url    string
	alias  string
}

type resolution struct {
	registry *Registry
	ctx      context.Context
	parent   context.Context
	track    Track
	rejected []PlaybackChoice
	failures resolveFailures
	pending  map[string]chan catalogReply
	catalogs map[string]catalogReply
	attempts map[sourcePlatform]*targetAttempts
	fallback [tierStandard + 1][]fallbackAudio
}

func (r *Registry) Resolve(parent context.Context, track Track, quality string, rejected ...PlaybackChoice) (Resolved, error) {
	if len(r.entries) == 0 {
		return Resolved{}, errors.New(string(proto.ErrMusicNoSource))
	}
	ctx, cancel := context.WithTimeout(parent, resolveTotalTimeout)
	defer cancel()
	track = tagTrack(track)
	if quality == "" {
		quality = "flac"
	}
	targets := r.resolveTargets(track, quality)
	s := resolution{
		registry: r, ctx: ctx, parent: parent, track: track, rejected: rejected,
		failures: make(resolveFailures), pending: r.searchAlternates(ctx, track, targets),
		catalogs: make(map[string]catalogReply), attempts: make(map[sourcePlatform]*targetAttempts),
	}
	for _, target := range targets {
		s.attempts[target.sourcePlatform] = &targetAttempts{}
	}
	for _, useCooling := range []bool{false, true} {
		s.fallback = [tierStandard + 1][]fallbackAudio{}
		for tier := qualityTier(quality); tier <= tierStandard && ctx.Err() == nil; tier++ {
			for _, cached := range s.fallback[tier] {
				if result := s.tryAudio(cached, tier); result.Audio.Body != nil {
					return result, nil
				}
			}
			for _, target := range targets {
				if (target.rank == cooling) != useCooling || s.remaining(target) <= 0 {
					continue
				}
				if result := s.tryTarget(target, tier); result.Audio.Body != nil {
					return result, nil
				}
			}
		}
	}
	return Resolved{}, s.failures.err(ctx.Err())
}

func (s *resolution) remaining(target resolveTarget) time.Duration {
	attempts := s.attempts[target.sourcePlatform]
	if attempts.stopped || s.ctx.Err() != nil {
		return 0
	}
	budget := resolveTargetBudget
	if target.rank == cooling {
		budget = resolveAudioOpenTimeout
	}
	if attempts.spent >= budget {
		attempts.stopped = true
		s.failures.add(target.label(), "source/platform time budget exhausted", true)
		s.registry.coolTarget(target.sourcePlatform, 5*time.Minute)
		return 0
	}
	return budget - attempts.spent
}

func (target resolveTarget) label() string {
	name := target.name
	if name == "" {
		name = target.id
	}
	if name == "" {
		return target.platform
	}
	return fmt.Sprintf("%s[%s]", target.platform, truncateUTF8(name, 100))
}

func (s *resolution) tryTarget(target resolveTarget, tier int) Resolved {
	aliases := resolveTierAliases(target.qualities, tier)
	if len(aliases) == 0 {
		return Resolved{}
	}
	attempts := s.attempts[target.sourcePlatform]
	if slices.ContainsFunc(s.rejected, func(choice PlaybackChoice) bool {
		return choice.SourceID == target.id && choice.Platform == target.platform && choice.Quality == ""
	}) {
		return Resolved{}
	}
	if !attempts.lookupDone {
		attempts.lookupDone = true
		if target.direct {
			attempts.tracks = []Track{s.track}
		} else {
			s.loadCatalog(target)
		}
	}
	triedTracks := len(attempts.tracks)
	if result := s.tryTracks(target, attempts.tracks, aliases, tier); result.Audio.Body != nil {
		return result
	}
	if !target.direct && !attempts.scriptLookup && (tier != tierLossless || triedTracks == 0) && s.remaining(target) > 0 {
		attempts.scriptLookup = true
		s.loadScriptCatalog(target)
		return s.tryTracks(target, attempts.tracks[triedTracks:], aliases, tier)
	}
	return Resolved{}
}

func resolveTierAliases(aliases []string, tier int) []string {
	var selected []string
	var previous string
	for _, alias := range aliases {
		quality := Quality(alias)
		if qualityTier(quality) != tier || quality == previous {
			continue
		}
		if tier == tierLossless && len(selected) != 0 && quality != "flac" {
			continue
		}
		selected = append(selected, alias)
		previous = quality
	}
	return selected
}

func (s *resolution) loadCatalog(target resolveTarget) {
	reply, ok := s.catalogs[target.platform]
	if !ok && s.pending[target.platform] != nil {
		select {
		case reply = <-s.pending[target.platform]:
			s.catalogs[target.platform] = reply
		case <-s.ctx.Done():
			return
		}
	}
	s.addCatalogTracks(target, reply, "catalog search")
}

func (s *resolution) loadScriptCatalog(target resolveTarget) {
	searchSource := func(box *Sandbox) {
		rem := s.remaining(target)
		if rem <= 0 || !slices.Contains(box.caps[target.platform].Actions, "musicSearch") {
			return
		}
		start := time.Now()
		ctx, cancel := context.WithTimeout(s.ctx, min(resolveAltSearchTimeout, rem))
		result, err := s.registry.matchingCatalog(ctx, box, target.platform, s.track)
		cancel()
		s.attempts[target.sourcePlatform].spent += time.Since(start)
		s.addCatalogTracks(target, catalogReply{result, err}, "source search")
	}
	attempts := s.attempts[target.sourcePlatform]
	before := len(attempts.tracks)
	searchSource(target.sandbox)
	for _, source := range s.registry.entries {
		if len(attempts.tracks) != before || s.remaining(target) <= 0 {
			break
		}
		if source.sandbox != target.sandbox {
			searchSource(source.sandbox)
		}
	}
	if len(attempts.tracks) == 0 && len(s.failures[target.label()]) == 0 && s.ctx.Err() == nil {
		s.failures.add(target.label(), "no matching track in catalog", false)
	}
}

func (s *resolution) addCatalogTracks(target resolveTarget, reply catalogReply, label string) {
	if reply.err != nil && s.ctx.Err() == nil {
		s.failures.add(target.label(), label+": "+strings.TrimPrefix(reply.err.Error(), target.platform+" search "), false)
	}
	attempts := s.attempts[target.sourcePlatform]
	for _, candidate := range reply.result.Tracks {
		if Matches(s.track, candidate) && !slices.ContainsFunc(attempts.tracks, func(t Track) bool { return t.ID == candidate.ID }) {
			attempts.tracks = append(attempts.tracks, tagTrack(candidate))
		}
	}
}

func (s *resolution) tryTracks(target resolveTarget, tracks []Track, aliases []string, tier int) Resolved {
	for _, track := range tracks {
		for _, alias := range aliases {
			if s.remaining(target) <= 0 {
				return Resolved{}
			}
			item := fallbackAudio{target: target, track: track, alias: alias}
			if result := s.tryAudio(item, tier); result.Audio.Body != nil {
				return result
			}
		}
	}
	return Resolved{}
}

func (s *resolution) tryAudio(item fallbackAudio, tier int) Resolved {
	target := item.target
	choice := PlaybackChoice{SourceID: target.id, TrackID: item.track.ID, Quality: Quality(item.alias), Platform: target.platform}
	if s.remaining(target) <= 0 || slices.ContainsFunc(s.rejected, func(old PlaybackChoice) bool {
		return old.SourceID == choice.SourceID && (old.TrackID == choice.TrackID && old.Quality == choice.Quality ||
			old.Platform == choice.Platform && old.Quality == "")
	}) {
		return Resolved{}
	}

	cached := item.url != ""
	if !cached {
		if tier == tierLossless {
			attempts := s.attempts[target.sourcePlatform]
			key := choice.TrackID + ":" + choice.Quality
			if slices.Contains(attempts.losslessTried, key) {
				return Resolved{}
			}
			attempts.losslessTried = append(attempts.losslessTried, key)
		}
		var err error
		item.url, err = s.fetchURL(item)
		if err != nil {
			s.fail(target, choice, err, 0)
			return Resolved{}
		}
	}
	audio, err := s.openAudio(item)
	if cached && err != nil && (audio.Status == 403 || audio.Status == 410) && s.remaining(target) > 0 {
		// Expired signed URLs get one fresh script call before cooling the source.
		item.url, err = s.fetchURL(item)
		if err != nil {
			s.fail(target, choice, err, 0)
			return Resolved{}
		}
		audio, err = s.openAudio(item)
	}
	if err != nil {
		s.fail(target, choice, err, audio.Status)
		return Resolved{}
	}
	if s.ctx.Err() != nil {
		audio.Body.Close()
		return Resolved{}
	}
	check, err := validateCompleteAudio(audio, item.track, choice.Quality)
	if err != nil {
		audio.Body.Close()
		if IsTrialAudio(err) {
			s.fail(target, choice, err, audio.Status)
		} else {
			s.failures.add(target.label(), err.Error(), false)
			s.attempts[target.sourcePlatform].previous = ""
		}
		return Resolved{}
	}
	s.attempts[target.sourcePlatform].previous = ""
	actualQuality := check.quality(choice.Quality)
	if check.EffectiveTier > tier {
		audio.Body.Close()
		s.fallback[check.EffectiveTier] = append(s.fallback[check.EffectiveTier], item)
		return Resolved{}
	}
	if audio.Size >= 0 {
		s.registry.recordHealth(target.sourcePlatform, healthy)
	}
	return Resolved{
		Track: item.track, Source: target.name, Quality: actualQuality, Audio: audio, Choice: choice, BitrateKbps: check.BitrateKbps,
		network: s.registry.network, sandbox: target.sandbox, trialSong: trialSongKey(s.track),
	}
}

func (s *resolution) fetchURL(item fallbackAudio) (string, error) {
	ctx, cancel := context.WithTimeout(s.ctx, min(resolveURLTimeout, s.remaining(item.target)))
	defer cancel()
	start := time.Now()
	raw, err := musicURL(ctx, item.target.sandbox, item.track, item.alias)
	s.attempts[item.target.sourcePlatform].spent += time.Since(start)
	if ctx.Err() != nil {
		return "", ctx.Err()
	}
	return raw, err
}

func (s *resolution) openAudio(item fallbackAudio) (Audio, error) {
	budget := min(resolveAudioOpenTimeout, s.remaining(item.target))
	if budget <= 0 {
		return Audio{}, context.DeadlineExceeded
	}
	start := time.Now()
	audio, err := s.registry.openResolvedAudio(s.ctx, s.parent, item.url, item.target.platform, budget)
	s.attempts[item.target.sourcePlatform].spent += time.Since(start)
	return audio, err
}

func (s *resolution) fail(target resolveTarget, choice PlaybackChoice, err error, status int) {
	if s.ctx.Err() != nil {
		return
	}
	attempts := s.attempts[target.sourcePlatform]
	if IsTrialAudio(err) {
		attempts.stopped = true
		s.registry.recordTrial(target.sourcePlatform, trialSongKey(s.track))
		s.failures.add(target.label(), err.Error(), true)
		return
	}

	message, _, _ := strings.Cut(strings.ToLower(strings.Join(strings.Fields(err.Error()), " ")), " at ")
	var cooldown time.Duration
	switch {
	case rateLimitError(err, status):
		cooldown = 3 * time.Minute
	case status == 401 || status == 403 || status >= 500 || platformFailure(err):
		cooldown = 5 * time.Minute
	case message != "" && message == attempts.previous && choice.TrackID == attempts.previousChoice.TrackID &&
		choice.Quality != attempts.previousChoice.Quality:
		cooldown = 3 * time.Minute
	}
	attempts.previous = message
	attempts.previousChoice = choice
	s.failures.add(target.label(), err.Error(), cooldown > 0)
	if cooldown > 0 {
		attempts.stopped = true
		s.registry.coolTarget(target.sourcePlatform, cooldown)
	}
}

func platformFailure(err error) bool {
	status := errorHTTPStatus(err, 0)
	if rateLimitError(err, status) || status == 401 || status == 403 || status >= 500 ||
		errors.Is(err, context.DeadlineExceeded) || errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
		return true
	}
	var scriptErr scriptException
	var netErr net.Error
	message := strings.ToLower(err.Error())
	if errors.As(err, &netErr) || errors.As(err, &scriptErr) && !strings.HasPrefix(message, "error:") {
		return true
	}
	// JavaScript can propagate native request errors as strings.
	return hasAnyMarker(message,
		"typeerror:", "referenceerror:", "syntaxerror:", "rangeerror:", "maximum script call stack",
		"no such host", "could not connect", "connection refused", "connection reset", "network is unreachable",
		"temporary failure in name resolution", "host has no addresses", "i/o timeout", "context deadline exceeded",
		"tls", "unexpected eof", "key expired", "invalid key", "key invalid", "key失效", "key 失效",
		"api 维护", "api维护", "under maintenance", "network destination is blocked") ||
		strings.HasSuffix(message, " eof") || message == "eof"
}

type resolvedBody struct {
	io.ReadCloser
	cancel context.CancelFunc
}

func (b resolvedBody) Close() error {
	b.cancel()
	return b.ReadCloser.Close()
}

func (r *Registry) openResolvedAudio(ctx, parent context.Context, url, platform string, timeout time.Duration) (Audio, error) {
	// The resolve budget covers opening the response and reading its audio header.
	// The caller's context controls the stream after that.
	probe, stopProbe := context.WithTimeout(ctx, timeout)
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
		audio.Body = nil
		return audio, err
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
	if limit < len("…") {
		return ""
	}
	cut := limit - len("…")
	for cut > 0 && !utf8.RuneStart(message[cut]) {
		cut--
	}
	return message[:cut] + "…"
}
