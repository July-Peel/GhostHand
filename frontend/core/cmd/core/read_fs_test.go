//go:build windows || linux

package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"strings"
	"testing"
)

type observedFileRead struct {
	reader    io.Reader
	bytes     int
	afterRead func()
}

func (r *observedFileRead) Read(p []byte) (int, error) {
	n, err := r.reader.Read(p)
	r.bytes += n
	if r.afterRead != nil {
		r.afterRead()
	}
	return n, err
}

func TestReadFSEarlyStopAndCancel(t *testing.T) {
	source := strings.Repeat("a line of text\n", 1<<16)
	reader := &observedFileRead{reader: strings.NewReader(source)}
	raw, err := readText(context.Background(), reader, "large.log", 1, 50)
	if err != nil {
		t.Fatal(err)
	}
	var result struct {
		Returned  int  `json:"lines_returned"`
		Truncated bool `json:"truncated"`
		Estimated bool `json:"total_lines_estimated"`
	}
	if err := json.Unmarshal(raw, &result); err != nil {
		t.Fatal(err)
	}
	if result.Returned != 50 || !result.Truncated || !result.Estimated || reader.bytes > (16<<10)+1 {
		t.Fatalf("report = %+v, read %d bytes", result, reader.bytes)
	}

	long := &observedFileRead{reader: strings.NewReader(strings.Repeat("x", 1<<20))}
	if _, err := readText(context.Background(), long, "long-line.log", 1, 50); err != nil {
		t.Fatal(err)
	}
	if long.bytes > maxFSReadBytes+(16<<10) {
		t.Fatalf("long line read %d bytes", long.bytes)
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	reader = &observedFileRead{reader: strings.NewReader(source), afterRead: cancel}
	if _, err := readText(ctx, reader, "large.log", 7000, 50); !errors.Is(err, context.Canceled) {
		t.Fatalf("read returned %v after cancellation", err)
	}
}
