//go:build linux && !android && !android_agent

package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"

	"ghosthand/proto"
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
)

func osVersion() string {
	if data, err := os.ReadFile("/etc/os-release"); err == nil {
		for _, line := range strings.Split(string(data), "\n") {
			if val, ok := strings.CutPrefix(strings.TrimSpace(line), "PRETTY_NAME="); ok {
				val = strings.Trim(val, `"'`)
				if val != "" {
					if len(val) > 120 {
						val = val[:120]
					}
					return val
				}
			}
		}
	}
	if rel, err := os.ReadFile("/proc/sys/kernel/osrelease"); err == nil {
		if s := strings.TrimSpace(string(rel)); s != "" {
			return "Linux " + s
		}
	}
	return "Linux"
}

func powerStatus() (*int, *bool) {
	matches, err := filepath.Glob("/sys/class/power_supply/BAT*")
	if err != nil || len(matches) == 0 {
		return nil, nil
	}
	capRaw, err := os.ReadFile(filepath.Join(matches[0], "capacity"))
	if err != nil {
		return nil, nil
	}
	pct, err := strconv.Atoi(strings.TrimSpace(string(capRaw)))
	if err != nil || pct < 0 || pct > 100 {
		return nil, nil
	}
	var charging *bool
	if stRaw, err := os.ReadFile(filepath.Join(matches[0], "status")); err == nil {
		c := strings.EqualFold(strings.TrimSpace(string(stRaw)), "Charging")
		charging = &c
	}
	return &pct, charging
}

func keepAwake() func() { return func() {} }

func corePowerScreen(context.Context, proto.GUIArgs) (json.RawMessage, bool, error) {
	return nil, false, errors.New("E_CAP_UNSUPPORTED")
}

func startUninstallWorker(ctx context.Context) (uninstallWorker, error) {
	script := `read -r line || exit 1
[ "$line" = "uninstall" ] || exit 1
sleep 1
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
    systemctl stop ghosthand-core.service 2>/dev/null || true
    systemctl disable ghosthand-core.service 2>/dev/null || true
    rm -f /etc/systemd/system/ghosthand-core.service
    systemctl daemon-reload 2>/dev/null || true
elif command -v rc-service >/dev/null 2>&1; then
    rc-service ghosthand-core stop 2>/dev/null || true
    rc-update del ghosthand-core default 2>/dev/null || true
    rm -f /etc/init.d/ghosthand-core
fi
rm -rf /opt/ghosthand /etc/ghosthand /var/log/ghosthand-core.log
`
	cmd := exec.Command("/bin/sh", "-c", script)
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return uninstallWorker{}, err
	}
	if err := cmd.Start(); err != nil {
		_ = stdin.Close()
		return uninstallWorker{}, err
	}
	done := make(chan error, 1)
	go func() {
		done <- cmd.Wait()
	}()
	return uninstallWorker{input: stdin, done: done}, nil
}

func startPlatform(_ context.Context, _ context.CancelFunc, _ string, _ bool) (*host, <-chan struct{}) {
	done := make(chan struct{})
	close(done)
	return newHost("headless", "none"), done
}

func installServiceFlag(cfg configuration) error {
	if os.Geteuid() != 0 {
		return errors.New("--install requires root privileges")
	}
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	if err := os.MkdirAll("/opt/ghosthand", 0755); err != nil {
		return err
	}
	if err := os.MkdirAll("/etc/ghosthand", 0700); err != nil {
		return err
	}
	targetBin := "/opt/ghosthand/ghosthand-core"
	if exe != targetBin {
		data, err := os.ReadFile(exe)
		if err != nil {
			return err
		}
		if err := os.WriteFile(targetBin+".new", data, 0755); err != nil {
			return err
		}
		if err := os.Rename(targetBin+".new", targetBin); err != nil {
			return err
		}
	}
	envContent := fmt.Sprintf("GH_SERVER=%s\nGH_KEY=%s\nGH_FINGERPRINT=%s\n", cfg.Server, cfg.Key, cfg.Pin)
	if err := os.WriteFile("/etc/ghosthand/agent.env", []byte(envContent), 0600); err != nil {
		return err
	}
	if hasSystemd() {
		unit := `[Unit]
Description=GhostHand Linux Agent
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
EnvironmentFile=/etc/ghosthand/agent.env
ExecStart=/opt/ghosthand/ghosthand-core --service
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
`
		if err := os.WriteFile("/etc/systemd/system/ghosthand-core.service", []byte(unit), 0644); err != nil {
			return err
		}
		for _, args := range [][]string{{"daemon-reload"}, {"enable", "ghosthand-core.service"}, {"restart", "ghosthand-core.service"}} {
			if out, err := exec.Command("systemctl", args...).CombinedOutput(); err != nil {
				return fmt.Errorf("systemctl %v: %s", args, strings.TrimSpace(string(out)))
			}
		}
		return nil
	}
	if _, err := exec.LookPath("rc-service"); err == nil {
		rcScript := `#!/sbin/openrc-run

name="ghosthand-core"
description="GhostHand Linux Agent"
command="/opt/ghosthand/ghosthand-core"
command_args="--service"
command_background="yes"
pidfile="/run/ghosthand-core.pid"
output_log="/var/log/ghosthand-core.log"
error_log="/var/log/ghosthand-core.log"

depend() {
    need net
    after firewall
}

start_pre() {
    if [ -r /etc/ghosthand/agent.env ]; then
        while IFS='=' read -r k v; do
            case "$k" in
                ''|'#'*) continue ;;
            esac
            export "$k=$v"
        done < /etc/ghosthand/agent.env
    fi
}
`
		if err := os.WriteFile("/etc/init.d/ghosthand-core", []byte(rcScript), 0755); err != nil {
			return err
		}
		_ = exec.Command("rc-update", "add", "ghosthand-core", "default").Run()
		if out, err := exec.Command("rc-service", "ghosthand-core", "restart").CombinedOutput(); err != nil {
			return fmt.Errorf("rc-service restart: %s", strings.TrimSpace(string(out)))
		}
		return nil
	}
	return errors.New("neither systemd nor OpenRC was detected on this host")
}

func uninstallServiceFlag() error {
	if os.Geteuid() != 0 {
		return errors.New("--uninstall requires root privileges")
	}
	if hasSystemd() {
		_ = exec.Command("systemctl", "stop", "ghosthand-core.service").Run()
		_ = exec.Command("systemctl", "disable", "ghosthand-core.service").Run()
		_ = os.Remove("/etc/systemd/system/ghosthand-core.service")
		_ = exec.Command("systemctl", "daemon-reload").Run()
	} else if _, err := exec.LookPath("rc-service"); err == nil {
		_ = exec.Command("rc-service", "ghosthand-core", "stop").Run()
		_ = exec.Command("rc-update", "del", "ghosthand-core", "default").Run()
		_ = os.Remove("/etc/init.d/ghosthand-core")
	}
	_ = os.RemoveAll("/etc/ghosthand")
	_ = os.RemoveAll("/opt/ghosthand")
	return nil
}

func hasSystemd() bool {
	if _, err := os.Stat("/run/systemd/system"); err != nil {
		return false
	}
	_, err := exec.LookPath("systemctl")
	return err == nil
}

func resolveUnixShell(requested string) (string, string) {
	candidates := []string{"/bin/bash", "/bin/ash", "/bin/sh"}
	switch requested {
	case "bash":
		candidates = []string{"/bin/bash", "bash", "/bin/ash", "/bin/sh"}
	case "ash":
		candidates = []string{"/bin/ash", "ash", "/bin/sh"}
	case "sh":
		candidates = []string{"/bin/sh", "sh"}
	}
	for _, c := range candidates {
		if p, err := exec.LookPath(c); err == nil {
			return p, filepath.Base(p)
		}
	}
	return "/bin/sh", "sh"
}

func readPlatformDisks() []diskStatus {
	data, err := os.ReadFile("/proc/mounts")
	if err != nil {
		return nil
	}
	seen := make(map[string]bool)
	var disks []diskStatus
	for _, line := range strings.Split(string(data), "\n") {
		fields := strings.Fields(line)
		if len(fields) < 2 || !strings.HasPrefix(fields[0], "/") {
			continue
		}
		mount := fields[1]
		if seen[mount] {
			continue
		}
		seen[mount] = true
		var stat syscall.Statfs_t
		if syscall.Statfs(mount, &stat) != nil || stat.Blocks == 0 {
			continue
		}
		bsize := uint64(stat.Bsize)
		disks = append(disks, diskStatus{
			Drive: mount,
			Total: stat.Blocks * bsize,
			Free:  stat.Bavail * bsize,
		})
	}
	return disks
}

func managePlatformProcess(ctx context.Context, args proto.GUIArgs) (json.RawMessage, error) {
	switch args.Action {
	case "service_status", "service_start", "service_stop", "service_restart":
		verb := strings.TrimPrefix(args.Action, "service_")
		var cmd *exec.Cmd
		if hasSystemd() {
			cmd = exec.CommandContext(ctx, "systemctl", verb, args.Name, "--no-pager")
		} else if _, err := exec.LookPath("rc-service"); err == nil {
			cmd = exec.CommandContext(ctx, "rc-service", args.Name, verb)
		} else if _, err := exec.LookPath("service"); err == nil {
			cmd = exec.CommandContext(ctx, "service", args.Name, verb)
		} else {
			return nil, errors.New("未检测到受支持的服务管理器 (systemd / OpenRC / service)")
		}
		out, err := cmd.CombinedOutput()
		if err != nil && args.Action != "service_status" {
			return nil, fmt.Errorf("服务操作失败: %s", strings.TrimSpace(string(out)))
		}
		state := "ok"
		if args.Action == "service_status" {
			if err == nil {
				state = "running"
			} else {
				state = "stopped"
			}
		}
		return json.Marshal(map[string]any{
			"status":  "ok",
			"action":  args.Action,
			"service": args.Name,
			"state":   state,
			"output":  strings.TrimSpace(string(out)),
		})
	default:
		return nil, errors.New("E_CAP_UNSUPPORTED")
	}
}

func manageProcess(ctx context.Context, args proto.GUIArgs) (json.RawMessage, error) {
	return manageUnixProcess(ctx, args)
}

func scriptTempDir() string { return "" }
