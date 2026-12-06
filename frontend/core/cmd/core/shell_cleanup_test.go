//go:build windows || linux

package main

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"testing"
	"time"
)

func TestShellTimeoutKillsGrandchild(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	marker := filepath.Join(t.TempDir(), "grandchild.pid")
	args := []string{"-test.run=^TestShellChildProcess$", "--", "ghosthand-shell-lifecycle", "parent", marker}
	start := time.Now()
	timedOut, err := runShellCleanupTest(context.Background(), exe, args)
	if err != nil || !timedOut {
		t.Fatalf("expected shell timeout, got timeout=%v, error=%v", timedOut, err)
	}
	if time.Since(start) > 7*time.Second {
		t.Fatal("shell pipe did not drain promptly")
	}
	raw, err := os.ReadFile(marker)
	if err != nil {
		t.Fatalf("grandchild did not start: %v", err)
	}
	pid, err := strconv.Atoi(string(raw))
	if err != nil {
		t.Fatal(err)
	}
	for deadline := time.Now().Add(time.Second); shellTestProcessRunning(pid); {
		if time.Now().After(deadline) {
			t.Fatalf("grandchild %d still running", pid)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestShellChildProcess(t *testing.T) {
	dash := slices.Index(os.Args, "--")
	if dash < 0 || len(os.Args) != dash+4 || os.Args[dash+1] != "ghosthand-shell-lifecycle" {
		return
	}
	mode, marker := os.Args[dash+2], os.Args[dash+3]
	if mode == "parent" {
		child := exec.Command(os.Args[0], "-test.run=^TestShellChildProcess$", "--", "ghosthand-shell-lifecycle", "child", marker)
		configureShellTestChild(child)
		child.Stdout, child.Stderr = os.Stdout, os.Stderr
		if err := child.Run(); err != nil {
			t.Fatal(err)
		}
		return
	}
	if err := os.WriteFile(marker, []byte(strconv.Itoa(os.Getpid())), 0600); err != nil {
		t.Fatal(err)
	}
	time.Sleep(12 * time.Second)
}
