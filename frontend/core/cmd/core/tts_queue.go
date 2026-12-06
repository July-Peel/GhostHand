package main

import (
	"context"
	"log/slog"
	"time"
)

// The caller holds playerMu. Epochs invalidate work prepared for an earlier position.
func (s *speechSession) cancelPrefetch() {
	s.queueEpoch++
	if s.prefetch != nil {
		s.prefetch()
		s.prefetch = nil
	}
}

func (a *agent) queueSpeechLocked(s *speechSession) {
	index := s.index + 1
	if !s.nativeQueue || s.seeking || s.dequeueing || s.next != nil || s.prefetch != nil || index >= len(s.chunks) {
		return
	}
	if s.nextError != nil {
		if s.awaitingChunk {
			a.stopSpeechLocked(s)
		}
		return
	}
	ctx, cancel := context.WithCancel(s.ctx)
	s.prefetch = cancel
	s.queueEpoch++
	epoch := s.queueEpoch
	go a.prepareSpeechQueue(ctx, cancel, s, index, epoch)
}

func (a *agent) prepareSpeechQueue(ctx context.Context, cancel context.CancelFunc, s *speechSession, index, epoch int) {
	defer cancel()
	r := a.audio
	chunk, err := r.readSpeech(ctx, s, index)
	r.playerMu.Lock()
	if r.speech != s || s.queueEpoch != epoch || ctx.Err() != nil {
		r.playerMu.Unlock()
		return
	}
	if err == nil && chunk.ConfigKey != r.speechConfig(s.args).Hash() {
		s.prefetch = nil
		a.queueSpeechLocked(s)
		r.playerMu.Unlock()
		return
	}
	if err != nil {
		a.speechQueueFailedLocked(s, index, err)
		r.playerMu.Unlock()
		return
	}
	stream, play, err := a.stageSpeechChunk(s, index, s.revision, chunk)
	if err != nil {
		a.speechQueueFailedLocked(s, index, err)
		r.playerMu.Unlock()
		return
	}
	// Reserve the stream before the RPC. A transition can arrive before its reply.
	s.next, s.nextConfig = stream, chunk.ConfigKey
	r.playerMu.Unlock()

	call, stop := context.WithTimeout(ctx, 5*time.Second)
	_, err = a.audioRPCOn(call, s.link, "audio.enqueue", play)
	stop()

	r.playerMu.Lock()
	if r.speech != s || s.queueEpoch != epoch {
		r.playerMu.Unlock()
		return
	}
	s.prefetch = nil
	if err != nil && s.next == stream {
		r.proxy.release(stream, false)
		s.next, s.nextConfig = nil, ""
		a.speechQueueFailedLocked(s, index, err)
	} else if s.next == nil {
		a.queueSpeechLocked(s)
	}
	needsRefresh := err == nil && s.next == stream && s.nextConfig != r.speechConfig(s.args).Hash()
	r.playerMu.Unlock()
	if needsRefresh {
		a.refreshSpeechQueue()
	}
}

func (a *agent) speechQueueFailedLocked(s *speechSession, index int, err error) {
	slog.Warn("prepare next speech chunk", "chunk", index, "error", err)
	s.prefetch = nil
	s.nextError = err
	if s.awaitingChunk && !s.seeking {
		a.stopSpeechLocked(s)
	}
}

func (a *agent) stopSpeechLocked(s *speechSession) {
	r := a.audio
	r.speech = nil
	r.endSpeech(s)
	go a.stopHelperAudio(s.link, "tts", s.id, s.revision)
}

func (a *agent) refreshSpeechQueue() {
	r := a.audio
	r.playerMu.Lock()
	s := r.speech
	if s == nil || !s.nativeQueue || s.seeking || s.prefetch != nil || s.dequeueing {
		r.playerMu.Unlock()
		return
	}
	index := s.index + 1
	if s.nextError != nil {
		s.nextError = nil
		s.pipeline.Invalidate(index)
		a.queueSpeechLocked(s)
		r.playerMu.Unlock()
		return
	}
	if s.next == nil || s.nextConfig == r.speechConfig(s.args).Hash() {
		r.playerMu.Unlock()
		return
	}
	previous, revision := s.next, s.revision
	s.dequeueing = true
	r.playerMu.Unlock()

	ctx, cancel := context.WithTimeout(s.ctx, 3*time.Second)
	_, err := a.audioRPCOn(ctx, s.link, "audio.dequeue", map[string]any{
		"channel": "tts", "session_id": s.id, "revision": revision, "chunk_index": index,
	})
	cancel()

	r.playerMu.Lock()
	defer r.playerMu.Unlock()
	s.dequeueing = false
	// A transition may already be in progress. Helpers reject removal of the active item.
	if r.speech != s {
		return
	}
	if err == nil && s.revision == revision && s.next == previous {
		r.proxy.release(previous, false)
		s.next, s.nextConfig = nil, ""
		s.pipeline.Invalidate(index)
	}
	a.queueSpeechLocked(s)
}
