//go:build android || (linux && android_agent)

package main

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"
	"strings"

	"ghosthand/proto"
)

func machineFingerprint() (string, error) {
	path := filepath.Join(androidDir, "machine_id")
	if data, err := os.ReadFile(path); err == nil {
		id := strings.TrimSpace(string(data))
		if decoded, err := hex.DecodeString(id); err == nil && len(decoded) == sha256.Size {
			return id, nil
		}
		return "", errors.New("invalid Android machine_id")
	} else if !errors.Is(err, os.ErrNotExist) {
		return "", err
	}
	id := getprop("ro.serialno")
	if id == "" || strings.EqualFold(id, "unknown") {
		token, err := proto.NewToken()
		if err != nil {
			return "", err
		}
		id = token
	}
	digest := sha256.Sum256([]byte("ghosthand:android:" + id))
	id = hex.EncodeToString(digest[:])
	if err := writeAndroidFile(path, []byte(id+"\n"), 0600); err != nil {
		return "", err
	}
	return id, nil
}

func writeAndroidFile(path string, data []byte, mode os.FileMode) error {
	file, err := os.CreateTemp(filepath.Dir(path), ".tmp-*")
	if err != nil {
		return err
	}
	defer os.Remove(file.Name())
	_, err = file.Write(data)
	err = errors.Join(err, file.Chmod(mode), file.Sync(), file.Close())
	if err != nil {
		return err
	}
	return os.Rename(file.Name(), path)
}
