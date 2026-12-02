//go:build !windows && !linux

package main

import "os"

func audioDataDirectory() (string, error)    { return os.UserConfigDir() }
func replaceAudioFile(from, to string) error { return os.Rename(from, to) }
func installAudioFile(from, to string) error { return os.Link(from, to) }
