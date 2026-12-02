//go:build linux

package main

import (
	"errors"
	"os"

	"golang.org/x/sys/unix"
)

func audioDataDirectory() (string, error) { return "/data/adb/ghosthand/audio", nil }

func replaceAudioFile(from, to string) error { return os.Rename(from, to) }
func installAudioFile(from, to string) error {
	err := unix.Renameat2(unix.AT_FDCWD, from, unix.AT_FDCWD, to, unix.RENAME_NOREPLACE)
	if !errors.Is(err, unix.ENOSYS) && !errors.Is(err, unix.EINVAL) && !errors.Is(err, unix.EOPNOTSUPP) {
		return err
	}
	err = os.Link(from, to)
	if !errors.Is(err, unix.EPERM) && !errors.Is(err, unix.EOPNOTSUPP) && !errors.Is(err, unix.EXDEV) && !errors.Is(err, unix.ENOSYS) {
		return err
	}
	// Some Android shared-storage mounts support neither hard links nor renameat2.
	// An exclusive placeholder reserves the name until the completed file is renamed.
	reservation, err := os.OpenFile(to, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return err
	}
	identity, statErr := reservation.Stat()
	closeErr := reservation.Close()
	if err := errors.Join(statErr, closeErr); err != nil {
		_ = os.Remove(to)
		return err
	}
	if err := os.Rename(from, to); err != nil {
		if current, check := os.Stat(to); check == nil && os.SameFile(identity, current) {
			_ = os.Remove(to)
		}
		return err
	}
	return nil
}
