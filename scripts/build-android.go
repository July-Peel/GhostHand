// This command builds the signed Android release and its two module ZIP variants.
package main

import (
	"archive/zip"
	"bytes"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
)

func main() {
	if err := build(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func build() error {
	_, source, _, _ := runtime.Caller(0)
	root := filepath.Dir(filepath.Dir(source))
	output := flag.String("out", filepath.Join(root, "dist", "android"), "output directory")
	version := flag.String("version", "0.5.0", "release version")
	versionCode := flag.Int("version-code", 500, "positive Android version code")
	updateJSON := flag.String("update-json", "", "optional HTTPS URL for the root manager's module update manifest")
	flag.Parse()
	if !regexp.MustCompile("^[A-Za-z0-9][A-Za-z0-9._-]{0,29}$").MatchString(*version) || *versionCode < 1 {
		return errors.New("invalid Android release version")
	}
	if *updateJSON != "" {
		origin, err := url.Parse(*updateJSON)
		if err != nil || origin.Scheme != "https" || origin.Hostname() == "" || origin.User != nil ||
			strings.ContainsAny(*updateJSON, "\r\n") {
			return errors.New("module update URL must use HTTPS")
		}
	}
	for _, name := range []string{"GH_ANDROID_KEYSTORE", "GH_ANDROID_STORE_PASSWORD", "GH_ANDROID_KEY_ALIAS", "GH_ANDROID_KEY_PASSWORD"} {
		if os.Getenv(name) == "" {
			return fmt.Errorf("set %s to sign the Android APK", name)
		}
	}
	keystore, err := filepath.Abs(os.Getenv("GH_ANDROID_KEYSTORE"))
	if err != nil {
		return err
	}
	*output, err = filepath.Abs(*output)
	if err != nil {
		return err
	}

	stage, err := os.MkdirTemp("", "ghosthand-android-*")
	if err != nil {
		return err
	}
	defer os.RemoveAll(stage)
	core := filepath.Join(stage, "ghosthand-core")
	cmd := exec.Command("go", "build", "-tags", "android_agent", "-trimpath",
		"-ldflags=-s -w -X main.version="+*version, "-o", core, "./cmd/core")
	cmd.Dir = filepath.Join(root, "frontend", "core")
	cmd.Env = append(os.Environ(), "CGO_ENABLED=0", "GOOS=linux", "GOARCH=arm64")
	if err := run(cmd); err != nil {
		return err
	}
	assets := filepath.Join(stage, "assets")
	if err := os.Mkdir(assets, 0755); err != nil {
		return err
	}
	module := filepath.Join(root, "frontend", "android-module")
	lite := filepath.Join(assets, "ghosthand-module.zip")
	if err := zipModule(lite, module, core, "", *version, *versionCode, *updateJSON); err != nil {
		return err
	}

	app := filepath.Join(root, "frontend", "android-app")
	gradle := os.Getenv("GH_ANDROID_GRADLE")
	if gradle == "" {
		gradle = "gradle"
		wrapper := "gradlew"
		if runtime.GOOS == "windows" {
			wrapper = "gradlew.bat"
		}
		if info, err := os.Stat(filepath.Join(app, wrapper)); err == nil && info.Mode().IsRegular() {
			gradle = filepath.Join(app, wrapper)
		}
	}
	executable, err := exec.LookPath(gradle)
	if err != nil {
		return fmt.Errorf("find Gradle 8.9+: %w", err)
	}
	args := []string{"--no-daemon", "assembleRelease", "-PghosthandModuleAssets=" + assets,
		"-PghosthandVersion=" + *version, fmt.Sprintf("-PghosthandVersionCode=%d", *versionCode)}
	cmd = exec.Command(executable, args...)
	if runtime.GOOS == "windows" && (strings.EqualFold(filepath.Ext(executable), ".bat") || strings.EqualFold(filepath.Ext(executable), ".cmd")) {
		cmd = exec.Command("cmd.exe", append([]string{"/d", "/c", "call", executable}, args...)...)
	}
	cmd.Dir = app
	cmd.Env = append(os.Environ(), "GH_ANDROID_KEYSTORE="+keystore)
	if err := run(cmd); err != nil {
		return err
	}
	apk := filepath.Join(app, "app", "build", "outputs", "apk", "release", "app-release.apk")
	full := filepath.Join(stage, "ghosthand-module.zip")
	if err := zipModule(full, module, core, apk, *version, *versionCode, *updateJSON); err != nil {
		return err
	}
	if err := os.MkdirAll(*output, 0755); err != nil {
		return err
	}
	for _, file := range []struct{ source, name string }{
		{core, "ghosthand-core"}, {apk, "GhostHand.apk"}, {full, "ghosthand-module.zip"}, {lite, "ghosthand-module-lite.zip"},
	} {
		if err := exportFile(file.source, filepath.Join(*output, file.name)); err != nil {
			return err
		}
	}
	fmt.Println(*output)
	return nil
}

func run(cmd *exec.Cmd) error {
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("%s: %w", cmd.Path, err)
	}
	return nil
}

func zipModule(path, source, core, apk, version string, versionCode int, updateJSON string) error {
	file, err := os.Create(path)
	if err != nil {
		return err
	}
	archive := zip.NewWriter(file)
	add := func(name string, mode os.FileMode, source io.Reader) error {
		header := &zip.FileHeader{Name: name, Method: zip.Deflate}
		header.SetMode(mode)
		entry, err := archive.CreateHeader(header)
		if err != nil {
			return err
		}
		_, err = io.Copy(entry, source)
		return err
	}
	content := func() error {
		for _, name := range []string{"module.prop", "sepolicy.rule", "customize.sh", "service.sh", "action.sh", "uninstall.sh", "module_common.sh"} {
			data, err := os.ReadFile(filepath.Join(source, name))
			if err != nil {
				return err
			}
			data = bytes.ReplaceAll(data, []byte("\r\n"), []byte("\n"))
			mode := os.FileMode(0755)
			if name == "sepolicy.rule" {
				mode = 0644
			}
			if name == "module.prop" {
				mode = 0644
				lines := strings.Split(string(data), "\n")
				for i, line := range lines {
					if strings.HasPrefix(line, "version=") {
						lines[i] = "version=" + version
					}
					if strings.HasPrefix(line, "versionCode=") {
						lines[i] = fmt.Sprintf("versionCode=%d", versionCode)
					}
				}
				data = []byte(strings.Join(lines, "\n"))
				if updateJSON != "" {
					data = append(data, []byte("updateJson="+updateJSON+"\n")...)
				}
			}
			if err := add(name, mode, bytes.NewReader(data)); err != nil {
				return err
			}
		}
		binary, err := os.Open(core)
		if err != nil {
			return err
		}
		defer binary.Close()
		if err := add("bin/ghosthand-core", 0755, binary); err != nil {
			return err
		}
		if apk == "" {
			return nil
		}
		installer, err := os.Open(apk)
		if err != nil {
			return err
		}
		defer installer.Close()
		return add("apk/GhostHand.apk", 0644, installer)
	}
	return errors.Join(content(), archive.Close(), file.Close())
}

func exportFile(source, target string) error {
	input, err := os.Open(source)
	if err != nil {
		return err
	}
	defer input.Close()
	output, err := os.CreateTemp(filepath.Dir(target), ".android-release-*")
	if err != nil {
		return err
	}
	defer os.Remove(output.Name())
	_, err = io.Copy(output, input)
	if err := errors.Join(err, output.Chmod(0644), output.Close()); err != nil {
		return err
	}
	return os.Rename(output.Name(), target)
}
