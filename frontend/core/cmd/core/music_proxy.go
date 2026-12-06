package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

const maxAudioBytes = 512 << 20

type audioProxy struct {
	addr    string
	dir     string
	mu      sync.Mutex
	streams map[string]*audioStream
	old     []*audioStream
	cleanup *time.Timer
	closed  bool
	power   *powerGovernor
}
type audioStream struct {
	id, token, mime, path string
	local                 *os.File
	memory                []byte
	size                  int64
	cancel                context.CancelFunc
	mu                    sync.Mutex
	ready                 chan struct{}
	finished              chan struct{}
	notifyAt              int64
	expires               time.Time
	written               int64
	done                  bool
	err                   error
	refs                  int
	retired               bool
}

func newAudioProxy(ctx context.Context, dir string) (*audioProxy, error) {
	cache := filepath.Join(dir, "cache")
	if err := os.MkdirAll(cache, 0700); err != nil {
		return nil, err
	}
	removeAudioTemps(cache, "stream-", false)
	removeAudioTemps(dir, "speech-", true)
	dir = cache
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	p := &audioProxy{addr: "http://" + listener.Addr().String(), dir: dir, streams: map[string]*audioStream{}}
	server := &http.Server{Handler: http.HandlerFunc(p.serve), ReadHeaderTimeout: 5 * time.Second, IdleTimeout: 30 * time.Second}
	go func() { _ = server.Serve(listener) }()
	go func() {
		<-ctx.Done()
		_ = server.Close()
		p.mu.Lock()
		defer p.mu.Unlock()
		p.closed = true
		if p.cleanup != nil {
			p.cleanup.Stop()
			p.cleanup = nil
		}
		for _, stream := range p.streams {
			stream.close()
		}
		clear(p.streams)
		p.old = nil
	}()
	return p, nil
}
func removeAudioTemps(dir, prefix string, directories bool) {
	root, err := filepath.Abs(dir)
	if err != nil {
		return
	}
	entries, err := os.ReadDir(root)
	if err != nil {
		return
	}
	for _, entry := range entries {
		if !strings.HasPrefix(entry.Name(), prefix) || len(entry.Name()) <= len(prefix) || entry.Type()&os.ModeSymlink != 0 ||
			(directories && !entry.IsDir()) || (!directories && !entry.Type().IsRegular()) {
			continue
		}
		target := filepath.Join(root, entry.Name())
		if filepath.Dir(target) != root {
			continue
		}
		if directories {
			err = os.RemoveAll(target)
		} else {
			err = os.Remove(target)
		}
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			slog.Warn("clean audio temporary data", "path", target, "error", err)
		}
	}
}

func (p *audioProxy) register(s *audioStream) (string, error) {
	var secret [32]byte
	if _, err := rand.Read(secret[:]); err != nil {
		return "", err
	}
	s.id, s.token = hex.EncodeToString(secret[:16]), hex.EncodeToString(secret[16:])
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.closed {
		return "", context.Canceled
	}
	p.streams[s.id] = s
	return p.addr + "/stream/" + s.id + "?token=" + s.token, nil
}
func (p *audioProxy) bytes(data []byte, mime string) (*audioStream, string, error) {
	s := &audioStream{memory: data, mime: mime, size: int64(len(data))}
	path, err := p.register(s)
	return s, path, err
}
func (p *audioProxy) file(file *os.File, mime string, size int64) (*audioStream, string, error) {
	s := &audioStream{local: file, mime: mime, size: size}
	path, err := p.register(s)
	if err != nil {
		s.close()
		return nil, "", err
	}
	return s, path, err
}
func (p *audioProxy) stage(ctx context.Context, cancel context.CancelFunc, body io.ReadCloser, size int64, mime string, archive func(string)) (*audioStream, string, error) {
	return p.stageVerified(ctx, cancel, body, size, mime, archive, nil)
}

func (p *audioProxy) stageVerified(ctx context.Context, cancel context.CancelFunc, body io.ReadCloser, size int64, mime string, archive func(string), verify func(int64) error) (*audioStream, string, error) {
	if size == 0 || size < -1 || size > maxAudioBytes {
		body.Close()
		cancel()
		return nil, "", errors.New("audio exceeds cache size limit")
	}
	file, err := os.CreateTemp(p.dir, "stream-*")
	if err != nil {
		body.Close()
		cancel()
		return nil, "", err
	}
	s := &audioStream{path: file.Name(), size: size, mime: mime, finished: make(chan struct{}), cancel: cancel, refs: 1}
	path, err := p.register(s)
	if err != nil {
		file.Close()
		body.Close()
		s.close()
		s.put()
		return nil, "", err
	}
	releaseWork := p.power.AcquireWork("audio download")
	go func() {
		defer releaseWork()
		defer s.put()
		closeBody := sync.OnceFunc(func() { _ = body.Close() })
		stopClose := context.AfterFunc(ctx, closeBody)
		defer closeBody()
		defer stopClose()
		defer cancel()
		buf := make([]byte, 64<<10)
		var written int64
		limit := size
		if size < 0 {
			limit = maxAudioBytes + 1
		}
		_, err := io.CopyBuffer(progressWriter{file, s, &written}, io.LimitReader(body, limit), buf)
		if err == nil && size >= 0 && written != size {
			err = io.ErrUnexpectedEOF
		}
		if err == nil && written > maxAudioBytes {
			err = errors.New("audio exceeds cache size limit")
		}
		if err == nil && ctx.Err() != nil {
			err = ctx.Err()
		}
		closeErr := file.Close()
		if err == nil {
			err = closeErr
		}
		if err == nil && verify != nil {
			err = verify(written)
		}
		s.mu.Lock()
		if err == nil && (s.retired || ctx.Err() != nil) {
			err = context.Canceled
		}
		if size < 0 && err == nil {
			s.size = written
		}
		s.err, s.done = err, true
		s.notifyReaders()
		close(s.finished)
		s.mu.Unlock()
		if err == nil && archive != nil {
			archive(s.path)
		}
	}()
	return s, path, nil
}

type progressWriter struct {
	file    *os.File
	s       *audioStream
	written *int64
}

func (w progressWriter) Write(b []byte) (int, error) {
	n, err := w.file.Write(b)
	*w.written += int64(n)
	w.s.mu.Lock()
	w.s.written = *w.written
	if w.s.written >= w.s.notifyAt {
		w.s.notifyReaders()
	}
	w.s.mu.Unlock()
	return n, err
}

// The stream lock serializes registration and wakeups. A notification
// channel exists only while a reader is waiting for more data.
func (s *audioStream) waitForProgress(position int64) <-chan struct{} {
	next := position + (32 << 10)
	if position == 0 {
		next = 1 // Start playback as soon as the first bytes are available.
	}
	if s.size >= 0 {
		next = min(next, s.size)
	}
	if s.ready == nil {
		s.ready = make(chan struct{})
		s.notifyAt = next
	} else {
		s.notifyAt = min(s.notifyAt, next)
	}
	return s.ready
}

func (s *audioStream) notifyReaders() {
	if s.ready != nil {
		close(s.ready)
		s.ready = nil
	}
}

func (s *audioStream) acquire() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.retired {
		return false
	}
	s.refs++
	return true
}
func (s *audioStream) put() {
	s.mu.Lock()
	s.refs--
	cleanup := s.retired && s.refs == 0
	s.mu.Unlock()
	if cleanup {
		s.dispose()
	}
}
func (s *audioStream) close() {
	s.mu.Lock()
	if s.retired {
		s.mu.Unlock()
		return
	}
	s.retired = true
	s.notifyReaders()
	cleanup := s.refs == 0
	s.mu.Unlock()
	if s.cancel != nil {
		s.cancel()
	}
	if cleanup {
		s.dispose()
	}
}
func (s *audioStream) dispose() {
	if s.local != nil {
		_ = s.local.Close()
	}
	if s.cancel != nil {
		if err := os.Remove(s.path); err != nil && !errors.Is(err, os.ErrNotExist) {
			slog.Warn("remove retired audio stream", "path", s.path, "error", err)
		}
	}
}
func (p *audioProxy) release(s *audioStream, cache bool) {
	if s == nil {
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	s.mu.Lock()
	completed := s.cancel != nil && s.done && s.err == nil && !s.retired
	s.mu.Unlock()
	if cache && completed && !p.closed {
		if !slices.Contains(p.old, s) {
			s.expires = time.Now().Add(2 * time.Minute)
			p.old = append(p.old, s)
		}
		if len(p.old) > 3 {
			p.retire(p.old[0])
			p.old = slices.Delete(p.old, 0, 1)
		}
		p.scheduleCleanup()
		return
	}
	p.old = slices.DeleteFunc(p.old, func(old *audioStream) bool { return old == s })
	p.retire(s)
	p.scheduleCleanup()
}

func (p *audioProxy) retire(s *audioStream) {
	delete(p.streams, s.id)
	s.close()
}

func (p *audioProxy) scheduleCleanup() {
	if p.cleanup != nil {
		p.cleanup.Stop()
		p.cleanup = nil
	}
	if len(p.old) == 0 || p.closed {
		return
	}
	var timer *time.Timer
	timer = time.AfterFunc(time.Until(p.old[0].expires), func() {
		p.mu.Lock()
		defer p.mu.Unlock()
		if p.cleanup == timer {
			p.pruneLocked(time.Now())
		}
	})
	p.cleanup = timer
}

func (p *audioProxy) pruneExpired(now time.Time) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.pruneLocked(now)
}

func (p *audioProxy) pruneLocked(now time.Time) {
	for len(p.old) > 0 && !now.Before(p.old[0].expires) {
		p.retire(p.old[0])
		p.old = slices.Delete(p.old, 0, 1)
	}
	p.scheduleCleanup()
}

func (p *audioProxy) serve(w http.ResponseWriter, r *http.Request) {
	id, ok := strings.CutPrefix(r.URL.Path, "/stream/")
	if !ok {
		http.NotFound(w, r)
		return
	}
	p.mu.Lock()
	s := p.streams[id]
	p.mu.Unlock()
	if s == nil || subtle.ConstantTimeCompare([]byte(s.token), []byte(r.URL.Query().Get("token"))) != 1 || !s.acquire() {
		http.NotFound(w, r)
		return
	}
	defer s.put()
	if r.Method != "GET" && r.Method != "HEAD" {
		w.Header().Set("Allow", "GET, HEAD")
		w.WriteHeader(405)
		return
	}
	w.Header().Set("Content-Type", s.mime)
	w.Header().Set("Cache-Control", "private, no-store")
	if s.memory != nil {
		http.ServeContent(w, r, "audio", time.Time{}, bytes.NewReader(s.memory))
		return
	}
	if s.local != nil {
		http.ServeContent(w, r, "audio", time.Time{}, io.NewSectionReader(s.local, 0, s.size))
		return
	}
	f, err := os.Open(s.path)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	defer f.Close()
	rangeHeader := r.Header.Get("Range")
	s.mu.Lock()
	size, done, streamErr := s.size, s.done, s.err
	s.mu.Unlock()
	if size < 0 && !done && rangeHeader != "" && rangeHeader != "bytes=0-" && r.Method != "HEAD" {
		select {
		case <-r.Context().Done():
			return
		case <-s.finished:
		}
		s.mu.Lock()
		size, done, streamErr = s.size, s.done, s.err
		s.mu.Unlock()
	}
	if done && streamErr != nil {
		http.Error(w, "audio stream failed", http.StatusBadGateway)
		return
	}
	var begin int64
	end := int64(maxAudioBytes - 1)
	if size >= 0 {
		var partial, valid bool
		begin, end, partial, valid = audioRange(rangeHeader, size)
		w.Header().Set("Accept-Ranges", "bytes")
		if !valid {
			w.Header().Set("Content-Range", fmt.Sprintf("bytes */%d", size))
			w.WriteHeader(416)
			return
		}
		w.Header().Set("Content-Length", strconv.FormatInt(end-begin+1, 10))
		if partial {
			w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", begin, end, size))
			w.WriteHeader(206)
		}
	}
	if r.Method == "HEAD" {
		return
	}
	buf := make([]byte, 64<<10)
	for begin <= end {
		s.mu.Lock()
		available, done, streamErr := s.written, s.done, s.err
		if s.retired {
			s.mu.Unlock()
			panic(http.ErrAbortHandler)
		}
		if available <= begin {
			if done {
				s.mu.Unlock()
				if size < 0 && streamErr == nil {
					return
				}
				panic(http.ErrAbortHandler)
			}
			ready := s.waitForProgress(begin)
			s.mu.Unlock()
			if flush, ok := w.(http.Flusher); ok && begin > 0 {
				flush.Flush()
			}
			select {
			case <-r.Context().Done():
				return
			case <-ready:
			}
			continue
		}
		s.mu.Unlock()
		count := min(int64(len(buf)), end-begin+1, available-begin)
		n, err := f.ReadAt(buf[:count], begin)
		if n == 0 || err != nil && err != io.EOF {
			panic(http.ErrAbortHandler)
		}
		if _, err := w.Write(buf[:n]); err != nil {
			return
		}
		begin += int64(n)
	}
}
func audioRange(raw string, size int64) (int64, int64, bool, bool) {
	if raw == "" {
		return 0, size - 1, false, true
	}
	raw, ok := strings.CutPrefix(raw, "bytes=")
	a, b, split := strings.Cut(raw, "-")
	if !ok || !split || strings.Contains(b, ",") {
		return 0, 0, false, false
	}
	if a == "" {
		suffix, err := strconv.ParseInt(b, 10, 64)
		if err != nil || suffix <= 0 {
			return 0, 0, false, false
		}
		return max(0, size-suffix), size - 1, true, true
	}
	begin, err := strconv.ParseInt(a, 10, 64)
	if err != nil || begin < 0 || begin >= size {
		return 0, 0, false, false
	}
	end := size - 1
	if b != "" {
		n, err := strconv.ParseInt(b, 10, 64)
		if err != nil || n < begin {
			return 0, 0, false, false
		}
		end = min(n, end)
	}
	return begin, end, true, true
}
