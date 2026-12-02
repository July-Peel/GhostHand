//go:build android || (linux && android_agent)

package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"

	"ghosthand/proto"
)

func androidModuleScript(name string) (string, error) {
	for _, base := range []string{"/data/adb/modules/ghosthand", "/data/adb/modules_update/ghosthand", androidDir + "/module"} {
		path := filepath.Join(base, name)
		if regularCoreFile(path) {
			return path, nil
		}
	}
	return "", errors.New("GhostHand Android root module is missing")
}

func supportsCoreUpdate(core string) bool {
	_, err := androidModuleScript("service.sh")
	return os.Geteuid() == 0 && core == androidCore && regularCoreFile(core) && err == nil
}

func quietCoreUpdateCheck(*exec.Cmd) {}

func coreUpdateWorker(_ string, stage string) (*exec.Cmd, error) {
	script, err := androidModuleScript("service.sh")
	if err != nil {
		return nil, err
	}
	cmd := exec.Command(androidShell, script, "--apply-update", stage, strconv.Itoa(os.Getpid()))
	cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	return cmd, nil
}

func startUninstallWorker(_ context.Context) (uninstallWorker, error) {
	path, err := androidModuleScript("uninstall.sh")
	if err != nil {
		return uninstallWorker{}, err
	}
	cmd := exec.Command(androidShell, path, "--wait")
	cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	input, err := cmd.StdinPipe()
	if err != nil {
		return uninstallWorker{}, err
	}
	if err := cmd.Start(); err != nil {
		_ = input.Close()
		return uninstallWorker{}, err
	}
	done := make(chan error, 1)
	go func() { done <- cmd.Wait() }()
	return uninstallWorker{input: input, done: done}, nil
}

func (a *agent) runPlatformUpdate(ctx context.Context, op proto.Operation) error {
	cfg := *a.cfg.Load()
	if err := coreUpdateOrigin(cfg.Server); err != nil {
		return err
	}
	if err := verifyRelease(cfg, op.Release, proto.AndroidAPKUpdateComponent); err != nil {
		return err
	}
	stage, err := os.MkdirTemp(scriptTempDir(), "apk-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(stage)
	file := filepath.Join(stage, "GhostHand.apk")
	download, cancel := context.WithTimeout(ctx, 10*time.Minute)
	err = retry(download, func() error { return a.downloadCoreUpdate(download, *op.Release, file) })
	cancel()
	if err != nil {
		return err
	}
	currentPath, err := androidCommand(ctx, "pm", "path", "--user", "0", androidPackage)
	if err != nil || !strings.HasPrefix(currentPath, "package:") {
		return errors.New("请先在手机端安装 GhostHand APK")
	}
	if currentAPK := strings.TrimPrefix(strings.SplitN(currentPath, "\n", 2)[0], "package:"); currentAPK != "" {
		if digest, err := coreBinarySHA256(currentAPK); err == nil && digest == op.Release.SHA256 {
			return nil
		}
	}
	a.platform.androidMaintenance.Lock()
	defer a.platform.androidMaintenance.Unlock()
	if err := ctx.Err(); err != nil {
		return err
	}
	wasReady := a.platform.snapshot().HelperState == "ready"
	if link := a.platform.helperLink(); link != nil {
		_ = link.conn.Close()
	}
	a.platform.set("", "restarting")
	timeout, stop := context.WithTimeout(ctx, 90*time.Second)
	defer stop()
	// Streaming installation lets Package Manager verify the signer of the installed package.
	// --pkg prevents an APK intended for another application from being installed.
	input, err := os.Open(file)
	if err != nil {
		return err
	}
	defer input.Close()
	size := strconv.FormatInt(op.Release.Size, 10)
	cmd := exec.CommandContext(timeout, "/system/bin/pm", "install", "--user", "0", "-r", "--pkg", androidPackage, "-S", size, "-")
	cmd.Stdin = input
	output, err := cmd.CombinedOutput()
	if err != nil || strings.TrimSpace(string(output)) != "Success" {
		return fmt.Errorf("安装 GhostHand APK 失败: %s", strings.TrimSpace(string(output)))
	}
	signal(a.platform.sessionEvents)
	if wasReady && androidHelperEnabled(ctx) {
		ticker := time.NewTicker(250 * time.Millisecond)
		defer ticker.Stop()
		ready := time.NewTimer(18 * time.Second)
		defer ready.Stop()
		for a.platform.snapshot().HelperState != "ready" {
			select {
			case <-ctx.Done():
				return ctx.Err()
			case <-ready.C:
				return errors.New("APK 已安装，执行器尚未恢复连接")
			case <-ticker.C:
			}
		}
	}
	return nil
}

func platformOperation(ctx context.Context, kind proto.MessageType) error {
	switch kind {
	case proto.DeviceWake:
		_, _, err := corePowerScreen(ctx, proto.GUIArgs{Action: "wake"})
		return err
	case proto.DeviceScreenOff:
		_, _, err := corePowerScreen(ctx, proto.GUIArgs{Action: "screen_off"})
		return err
	case proto.DeviceReboot:
		_, err := androidCommand(ctx, "svc", "power", "reboot")
		return err
	default:
		return errUnsupportedOperation
	}
}
