package main

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

func TestAudioProxyCachesUnknownLength(t *testing.T) {
	ctx, stop := context.WithTimeout(context.Background(), 5*time.Second)
	defer stop()
	transfer, cancel := context.WithCancel(ctx)
	proxy := &audioProxy{addr: "http://127.0.0.1", dir: t.TempDir(), streams: make(map[string]*audioStream)}
	reader, writer := io.Pipe()
	defer writer.Close()
	content := []byte("ID3 content with an unknown total size")
	stream, address, err := proxy.stage(transfer, cancel, reader, -1, "audio/mpeg", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer proxy.release(stream, false)
	result := httptest.NewRecorder()
	done := make(chan struct{})
	go func() {
		defer close(done)
		proxy.serve(result, httptest.NewRequest(http.MethodGet, address, nil).WithContext(ctx))
	}()
	if _, err := writer.Write(content); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-done:
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	if result.Code != http.StatusOK || !bytes.Equal(result.Body.Bytes(), content) {
		t.Fatalf("streaming response: %d %q", result.Code, result.Body.Bytes())
	}
	rangeRequest := httptest.NewRequest(http.MethodGet, address, nil)
	rangeRequest.Header.Set("Range", "bytes=4-10")
	partial := httptest.NewRecorder()
	proxy.serve(partial, rangeRequest)
	if partial.Code != http.StatusPartialContent || !bytes.Equal(partial.Body.Bytes(), content[4:11]) {
		t.Fatalf("cached range response: %d %q", partial.Code, partial.Body.Bytes())
	}
}

func TestAudioProxyServesWhileCachingDownload(t *testing.T) {
	ctx, stop := context.WithTimeout(context.Background(), 5*time.Second)
	defer stop()
	transfer, cancel := context.WithCancel(ctx)
	proxy := &audioProxy{addr: "http://127.0.0.1", dir: t.TempDir(), streams: make(map[string]*audioStream)}
	reader, writer := io.Pipe()
	defer writer.Close()
	chunk := bytes.Repeat([]byte("ID3 audio"), 4096)
	cached := make(chan struct{})
	stream, address, err := proxy.stage(transfer, cancel, reader, int64(2*len(chunk)), "audio/mpeg", func(string) {
		close(cached)
	})
	if err != nil {
		t.Fatal(err)
	}
	defer proxy.release(stream, false)

	result := httptest.NewRecorder()
	served := make(chan struct{})
	go func() {
		defer close(served)
		proxy.serve(result, httptest.NewRequest(http.MethodGet, address, nil).WithContext(ctx))
	}()
	if _, err := writer.Write(chunk); err != nil {
		t.Fatal(err)
	}
	if _, err := writer.Write(chunk); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-served:
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	if result.Code != http.StatusOK || !bytes.Equal(result.Body.Bytes(), bytes.Repeat(chunk, 2)) {
		t.Fatalf("streaming response: status %d, received %d bytes", result.Code, result.Body.Len())
	}
	select {
	case <-cached:
	case <-ctx.Done():
		t.Fatalf("waiting for cached download: %v", ctx.Err())
	}
	proxy.release(stream, true)
	if proxy.streams[stream.id] != stream {
		t.Fatal("completed stream was not retained")
	}
}
