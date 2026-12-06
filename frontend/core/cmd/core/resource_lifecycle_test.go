package main

import (
	"context"
	"errors"
	"io"
	"os"
	"testing"
	"time"
)

func TestPowerGovernorLifecycle(t *testing.T) {
	idle := make(chan struct{}, 1)
	g := &powerGovernor{
		state: "idle", cooldown: 100 * time.Millisecond,
		onIdle: func() { idle <- struct{}{} },
	}
	defer g.close()

	first := g.AcquireWork("task")
	second := g.AcquireWork("terminal")
	if state := g.currentState(); state != "active" {
		t.Fatalf("state after acquiring work = %s", state)
	}
	first()
	first()
	if state := g.currentState(); state != "active" {
		t.Fatalf("state with terminal still open = %s", state)
	}
	second()
	if state := g.currentState(); state != "cooldown" {
		t.Fatalf("state after releasing all work = %s", state)
	}

	third := g.AcquireWork("audio")
	select {
	case <-idle:
		t.Fatal("idle hook ran with work active")
	case <-time.After(150 * time.Millisecond):
	}
	third()
	select {
	case <-idle:
	case <-time.After(3 * time.Second):
		t.Fatal("idle hook did not run")
	}
	if state := g.currentState(); state != "idle" {
		t.Fatalf("state after cooldown = %s", state)
	}
}

func TestAudioProxyReleaseCancelsInFlightDownload(t *testing.T) {
	p := &audioProxy{dir: t.TempDir(), streams: make(map[string]*audioStream)}
	body, upstream := io.Pipe()
	defer upstream.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	stream, _, err := p.stage(ctx, cancel, body, -1, "audio/mpeg", nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := upstream.Write([]byte("buffered audio")); err != nil {
		t.Fatal(err)
	}
	p.release(stream, true)
	if !errors.Is(ctx.Err(), context.Canceled) {
		t.Fatal("stream context was not cancelled")
	}
	select {
	case <-stream.finished:
	case <-time.After(3 * time.Second):
		t.Fatal("upstream read did not exit")
	}
	if len(p.old) != 0 || p.streams[stream.id] != nil {
		t.Fatal("unfinished download was retained")
	}
	for deadline := time.Now().Add(2 * time.Second); ; {
		_, err := os.Stat(stream.path)
		if errors.Is(err, os.ErrNotExist) {
			break
		}
		if err != nil || time.Now().After(deadline) {
			t.Fatalf("temporary stream still present: %v", err)
		}
		time.Sleep(10 * time.Millisecond)
	}
}
