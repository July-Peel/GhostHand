package agents

import (
	"archive/zip"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
)

const MaxAndroidInstallerFileSize = 256 << 20

var androidInstallerNames = []string{"ghosthand-core", "GhostHand.apk", "ghosthand-module.zip"}

type AndroidInstallerFile struct {
	Name string `json:"name"`
	Size int64  `json:"size"`
}

func (s *Service) SaveAndroidInstallerFile(name string, body io.Reader) (AndroidInstallerFile, error) {
	if !slices.Contains(androidInstallerNames, name) {
		return AndroidInstallerFile{}, ErrMissing
	}
	dir := filepath.Join(s.dir, "android-install")
	if err := os.MkdirAll(dir, 0700); err != nil {
		return AndroidInstallerFile{}, err
	}
	path, err := storeFile(dir, body, MaxAndroidInstallerFileSize)
	if err != nil {
		return AndroidInstallerFile{}, err
	}
	defer os.Remove(path)
	file, err := os.Open(path)
	if err != nil {
		return AndroidInstallerFile{}, err
	}
	info, err := file.Stat()
	if err != nil {
		file.Close()
		return AndroidInstallerFile{}, err
	}
	valid := validAndroidInstaller(name, file, info.Size())
	if err := file.Close(); err != nil {
		return AndroidInstallerFile{}, err
	}
	if !valid {
		return AndroidInstallerFile{}, ErrInvalid
	}
	if err := os.Rename(path, filepath.Join(dir, name)); err != nil {
		return AndroidInstallerFile{}, err
	}
	return AndroidInstallerFile{Name: name, Size: info.Size()}, nil
}

func validAndroidInstaller(name string, file io.ReaderAt, size int64) bool {
	if name == "ghosthand-core" {
		return linuxExecutableArch(file) == "arm64"
	}
	var magic [4]byte
	if _, err := file.ReadAt(magic[:], 0); err != nil || magic != [4]byte{'P', 'K', 3, 4} {
		return false
	}
	archive, err := zip.NewReader(file, size)
	if err != nil {
		return false
	}
	required := "module.prop"
	if name == "GhostHand.apk" {
		required = "AndroidManifest.xml"
	}
	for _, entry := range archive.File {
		if entry.Name == required && entry.Mode().IsRegular() && entry.UncompressedSize64 > 0 {
			return true
		}
	}
	return false
}

func (s *Service) OpenAndroidInstallerFile(name string) (*os.File, os.FileInfo, error) {
	if !slices.Contains(androidInstallerNames, name) {
		return nil, nil, ErrMissing
	}
	file, err := os.Open(filepath.Join(s.dir, "android-install", name))
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil, ErrMissing
	}
	if err != nil {
		return nil, nil, err
	}
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() {
		_ = file.Close()
		if err == nil {
			err = ErrMissing
		}
		return nil, nil, err
	}
	return file, info, nil
}

func (s *Service) AndroidInstallerFiles() ([]AndroidInstallerFile, error) {
	files := make([]AndroidInstallerFile, 0, len(androidInstallerNames))
	for _, name := range androidInstallerNames {
		file, info, err := s.OpenAndroidInstallerFile(name)
		if errors.Is(err, ErrMissing) {
			continue
		}
		if err != nil {
			return nil, err
		}
		_ = file.Close()
		files = append(files, AndroidInstallerFile{Name: name, Size: info.Size()})
	}
	return files, nil
}
