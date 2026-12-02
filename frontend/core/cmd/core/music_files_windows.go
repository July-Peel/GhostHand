package main

import (
	"ghosthand/launcher/state"
	"golang.org/x/sys/windows"
	"path/filepath"
)

func audioDataDirectory() (string, error) {
	return filepath.Join(state.DefaultRoot(), "runtime", "audio"), nil
}

func moveAudioFile(from, to string, flags uint32) error {
	source, err := windows.UTF16PtrFromString(from)
	if err != nil {
		return err
	}
	target, err := windows.UTF16PtrFromString(to)
	if err != nil {
		return err
	}
	return windows.MoveFileEx(source, target, flags|windows.MOVEFILE_WRITE_THROUGH)
}
func installAudioFile(from, to string) error { return moveAudioFile(from, to, 0) }
func replaceAudioFile(from, to string) error {
	return moveAudioFile(from, to, windows.MOVEFILE_REPLACE_EXISTING)
}
