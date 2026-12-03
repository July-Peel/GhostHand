//go:build android || (linux && android_agent)

package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"ghosthand/proto"
	"golang.org/x/sys/unix"
)

const androidDir = "/data/adb/ghosthand"
const androidShell = "/system/bin/sh"
const androidCore = androidDir + "/bin/ghosthand-core"
const androidPackage = "com.ghosthand.agent"

var androidDNS atomic.Pointer[[]string]
var androidDNSIndex atomic.Uint64
var androidPackageName = regexp.MustCompile("^([A-Za-z][A-Za-z0-9_]*[.])+[A-Za-z][A-Za-z0-9_]*$")
var androidScreenOff = regexp.MustCompile("(?m)(mWakefulness=(Asleep|Dozing)|Display Power: state=(OFF|DOZE|DOZE_SUSPEND))")
var androidScreenOn = regexp.MustCompile("(mWakefulness=Awake|Display Power: state=ON)")
var androidKeyguardShowing = regexp.MustCompile("(?im)(keyguardShowing|isStatusBarKeyguard|mShowingLockscreen|mKeyguardShowing|showing)\\s*[=:]\\s*true")
var androidKeyguardInsecure = regexp.MustCompile("(?im)^\\s*secure\\s*[=:]\\s*false\\s*$")
var androidKeyguardHidden = regexp.MustCompile("(?im)(keyguardShowing|isStatusBarKeyguard|mShowingLockscreen|mKeyguardShowing|showing)\\s*[=:]\\s*false")

func currentPlatform() proto.Platform { return proto.Android }

func platformSignals() []os.Signal { return []os.Signal{unix.SIGHUP} }

func androidCommand(ctx context.Context, name string, args ...string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "/system/bin/"+name, args...)
	output := cappedBuffer{limit: maxShellOutputBytes}
	cmd.Stdout, cmd.Stderr = &output, &output
	err := cmd.Run()
	value, _ := output.output()
	return strings.TrimSpace(value), err
}

func getprop(name string) string {
	value, _ := androidCommand(context.Background(), "getprop", name)
	return value
}

func osVersion() string {
	return trimUTF8Bytes(fmt.Sprintf("Android %s (%s)", getprop("ro.build.version.release"), getprop("ro.product.model")), 120)
}

func androidRootManager() string {
	for _, candidate := range []struct{ name, path string }{
		{"Magisk", "/data/adb/magisk/magisk"}, {"KernelSU", "/data/adb/ksu/bin/ksud"}, {"APatch", "/data/adb/ap/bin/apd"},
	} {
		if _, err := os.Stat(candidate.path); err == nil {
			return candidate.name
		}
	}
	for _, candidate := range []string{"magisk", "ksud", "apd"} {
		if _, err := exec.LookPath(candidate); err == nil {
			return candidate
		}
	}
	return "root"
}

func powerStatus() (*int, *bool) {
	const base = "/sys/class/power_supply/battery/"
	pct, capErr := os.ReadFile(base + "capacity")
	state, stateErr := os.ReadFile(base + "status")
	level, levelErr := strconv.Atoi(strings.TrimSpace(string(pct)))
	if capErr == nil && levelErr == nil && level >= 0 && level <= 100 && stateErr == nil {
		status := strings.ToLower(strings.TrimSpace(string(state)))
		if status != "" && status != "unknown" {
			charging := status == "charging" || status == "full"
			return &level, &charging
		}
	}
	var battery *int
	charging, hasPower := false, false
	output, err := androidCommand(context.Background(), "dumpsys", "battery")
	if err != nil {
		return nil, nil
	}
	for _, line := range strings.Split(output, "\n") {
		key, val, _ := strings.Cut(strings.TrimSpace(line), ":")
		val = strings.TrimSpace(val)
		switch key {
		case "level":
			if level, err := strconv.Atoi(val); err == nil && level >= 0 && level <= 100 {
				battery = &level
			}
		case "AC powered", "USB powered", "Wireless powered", "Dock powered":
			hasPower = true
			charging = charging || val == "true"
		}
	}
	if !hasPower {
		return battery, nil
	}
	return battery, &charging
}

func androidDesktop(ctx context.Context) string {
	power, err := androidCommand(ctx, "dumpsys", "power")
	if err != nil {
		return "no_session"
	}
	if androidScreenOff.MatchString(power) {
		return "screen_off"
	}
	if !androidScreenOn.MatchString(power) && !strings.Contains(power, "mInteractive=true") {
		return "no_session"
	}
	window, err := androidCommand(ctx, "dumpsys", "window", "policy")
	if err != nil {
		return "no_session"
	}
	if androidKeyguardShowing.MatchString(window) {
		return "locked"
	}
	if androidKeyguardHidden.MatchString(window) || strings.Contains(window, "mKeyguardDelegate=null") {
		return "unlocked"
	}
	return "no_session"
}

func refreshPlatformState(ctx context.Context, p *host) {
	p.set(androidDesktop(ctx), "")
}

func platformStatus(state proto.DeviceState, connected bool) {
	data, _ := json.Marshal(struct {
		proto.DeviceState
		Online  bool   `json:"online"`
		Version string `json:"version"`
	}{state, connected, version})
	_ = writeAndroidFile(filepath.Join(androidDir, "run", "status.json"), data, 0600)
}

func platformInfo(ctx context.Context, p *host, args proto.GUIArgs) any {
	refreshPlatformState(ctx, p)
	var temperature *float64
	if data, err := os.ReadFile("/sys/class/power_supply/battery/temp"); err == nil {
		if value, err := strconv.Atoi(strings.TrimSpace(string(data))); err == nil {
			degrees := float64(value) / 10
			temperature = &degrees
		}
	}
	return struct {
		proto.DeviceState
		systemMetrics
		Platform           proto.Platform `json:"platform"`
		OSVersion          string         `json:"os_version"`
		Arch               string         `json:"arch"`
		Root               string         `json:"root_manager"`
		BatteryTemperature *float64       `json:"battery_temp_c,omitempty"`
		LogicalCPUs        int            `json:"logical_cpu_count"`
		Memory             *memoryStatus  `json:"memory,omitempty"`
	}{p.snapshot(), readSystemMetrics(ctx, args), proto.Android, osVersion(), runtime.GOARCH, androidRootManager(), temperature, runtime.NumCPU(), deviceMemory()}
}

func platformLogs(ctx context.Context, since time.Time) [][]byte {
	var logs [][]byte
	appendLog := func(source, line string) {
		entry, _ := json.Marshal(map[string]string{"source": source, "message": trimUTF8Bytes(line, 2048)})
		logs = append(logs, entry)
	}
	if file, err := os.Open(filepath.Join(androidDir, "logs", "service.log")); err == nil {
		if info, err := file.Stat(); err == nil {
			_, _ = file.Seek(max(0, info.Size()-96<<10), 0)
		}
		scanner := bufio.NewScanner(file)
		for scanner.Scan() {
			line := scanner.Text()
			stamp, _, _ := strings.Cut(line, " ")
			if observed, err := time.Parse(time.RFC3339, stamp); err == nil && !observed.Before(since) {
				appendLog("service", line)
			}
		}
		_ = file.Close()
	}
	if pids, err := androidCommand(ctx, "pidof", androidPackage); err == nil {
		fields := strings.Fields(pids)
		if len(fields) > 0 {
			if _, err := strconv.Atoi(fields[0]); err == nil {
				if output, err := androidCommand(ctx, "logcat", "-d", "-t", since.Format("01-02 15:04:05.000"), "--pid="+fields[0]); err == nil {
					for _, line := range strings.Split(output, "\n") {
						appendLog("apk", line)
					}
				}
			}
		}
	}
	return logs
}

func resolveUnixShell(_ string) (string, string) { return androidShell, "sh" }
func resolveInteractiveShell() string            { return androidShell }
func scriptTempDir() string                      { return filepath.Join(androidDir, "tmp") }

func readPlatformDisks() []diskStatus {
	var disks []diskStatus
	for _, path := range []string{"/data", "/sdcard"} {
		var stat unix.Statfs_t
		if unix.Statfs(path, &stat) == nil {
			disks = append(disks, diskStatus{Drive: path, Total: stat.Blocks * uint64(stat.Bsize), Free: stat.Bavail * uint64(stat.Bsize)})
		}
	}
	return disks
}

func manageProcess(ctx context.Context, args proto.GUIArgs) (json.RawMessage, error) {
	if args.PID == 0 && androidPackageName.MatchString(args.Name) && (args.Action == "kill" || args.Action == "kill_tree") {
		if _, err := androidCommand(ctx, "am", "force-stop", "--user", "current", args.Name); err != nil {
			return nil, err
		}
		return json.Marshal(map[string]string{"status": "ok", "package": args.Name, "action": args.Action})
	}
	return manageUnixProcess(ctx, args)
}

func managePlatformProcess(context.Context, proto.GUIArgs) (json.RawMessage, error) {
	return nil, errors.New("E_CAP_UNSUPPORTED")
}

func corePowerScreen(ctx context.Context, args proto.GUIArgs) (json.RawMessage, bool, error) {
	switch args.Action {
	case "wake":
		acquireAndroidWakeLock("ghosthand_screen", 15*time.Second)
		if _, err := androidCommand(ctx, "input", "keyevent", "KEYCODE_WAKEUP"); err != nil {
			return nil, true, err
		}
		policy, err := androidCommand(ctx, "dumpsys", "window", "policy")
		if err == nil && androidKeyguardShowing.MatchString(policy) && androidKeyguardInsecure.MatchString(policy) {
			_, _ = androidCommand(ctx, "wm", "dismiss-keyguard")
		}
	case "keep_awake":
		duration := time.Duration(args.DurationSec) * time.Second
		if duration == 0 {
			duration = time.Minute
		}
		if err := acquireAndroidWakeLock("ghosthand_screen", duration); err != nil {
			return nil, true, err
		}
	case "screen_off", "lock_workstation":
		releaseAndroidWakeLock("ghosthand_screen")
		if _, err := androidCommand(ctx, "input", "keyevent", "KEYCODE_SLEEP"); err != nil {
			return nil, true, err
		}
	default:
		return nil, true, errors.New("E_CAP_UNSUPPORTED")
	}
	data, err := json.Marshal(map[string]string{"status": "ok", "desktop_state": androidDesktop(ctx)})
	return data, true, err
}

func refreshAndroidDNS() {
	var servers []string
	for _, name := range []string{"net.dns1", "net.dns2"} {
		if ip := net.ParseIP(getprop(name)); ip != nil {
			servers = append(servers, ip.String())
		}
	}
	servers = append(servers, "223.5.5.5", "8.8.8.8")
	androidDNS.Store(&servers)
}

func configurePlatformTransport() {
	if os.Getenv("SSL_CERT_DIR") == "" {
		_ = os.Setenv("SSL_CERT_DIR", "/system/etc/security/cacerts:/apex/com.android.conscrypt/cacerts")
	}
	refreshAndroidDNS()
	net.DefaultResolver = &net.Resolver{PreferGo: true, Dial: func(ctx context.Context, network, _ string) (net.Conn, error) {
		servers := *androidDNS.Load()
		index := androidDNSIndex.Add(1) - 1
		dialer := net.Dialer{Timeout: 2 * time.Second}
		return dialer.DialContext(ctx, network, net.JoinHostPort(servers[index%uint64(len(servers))], "53"))
	}}
}

func monitorAndroidNetlink(ctx context.Context, protocol int, groups uint32, onEvent func([]byte)) {
	fd, err := unix.Socket(unix.AF_NETLINK, unix.SOCK_RAW|unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK, protocol)
	if err != nil {
		slog.Warn("Android event socket unavailable", "protocol", protocol, "error", err)
		return
	}
	if err := unix.Bind(fd, &unix.SockaddrNetlink{Family: unix.AF_NETLINK, Groups: groups}); err != nil {
		_ = unix.Close(fd)
		slog.Warn("Android event socket bind failed", "protocol", protocol, "error", err)
		return
	}
	file := os.NewFile(uintptr(fd), "android-netlink")
	defer file.Close()
	stop := context.AfterFunc(ctx, func() { _ = file.Close() })
	defer stop()
	buf := make([]byte, 8192)
	for ctx.Err() == nil {
		n, err := file.Read(buf)
		if err != nil {
			return
		}
		onEvent(buf[:n])
	}
}

func startPlatform(ctx context.Context, _ context.CancelFunc, _ string, _ bool) (*host, <-chan struct{}) {
	p := newHost(androidDesktop(ctx), "unavailable")
	done := make(chan struct{})
	go monitorAndroidNetlink(ctx, unix.NETLINK_ROUTE, unix.RTMGRP_LINK|unix.RTMGRP_IPV4_IFADDR|unix.RTMGRP_IPV6_IFADDR, func(_ []byte) {
		refreshAndroidDNS()
		signal(p.wake)
	})
	go monitorAndroidNetlink(ctx, unix.NETLINK_KOBJECT_UEVENT, 1, func(message []byte) {
		if strings.Contains(string(message), "SUBSYSTEM=power_supply") {
			p.powerChanged()
		}
	})
	go func() {
		defer close(done)
		if os.Geteuid() == 0 {
			p.superviseAndroidHelper(ctx)
		}
	}()
	return p, done
}

func installServiceFlag(configuration) error {
	return errors.New("install the GhostHand module from the Android app or root manager")
}

func uninstallServiceFlag() error {
	script, err := androidModuleScript("uninstall.sh")
	if err != nil {
		return err
	}
	return exec.Command(androidShell, script, "--remove-apk").Run()
}
