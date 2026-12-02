//go:build linux && !android && !android_agent

package main

import (
	"os"
	"strings"
)

func resolveInteractiveShell() string {
	if envShell := strings.TrimSpace(os.Getenv("SHELL")); envShell != "" {
		if _, err := os.Stat(envShell); err == nil {
			return envShell
		}
	}
	for _, candidate := range []string{"/bin/bash", "/bin/ash", "/bin/sh"} {
		if _, err := os.Stat(candidate); err == nil {
			return candidate
		}
	}
	return "/bin/sh"
}
