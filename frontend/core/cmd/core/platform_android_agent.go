//go:build android || (linux && android_agent)

package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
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
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"ghosthand/proto"
	"ghosthand/proto/edgetts"
	"ghosthand/proto/musicsource"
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
	// fb0 reports blanking on some devices. Other values need a power query.
	blank, _ := os.ReadFile("/sys/class/graphics/fb0/blank")
	switch strings.TrimSpace(string(blank)) {
	case "1", "2", "3", "4":
		return "screen_off"
	}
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
	if p.helperLink() == nil {
		state := androidDesktop(ctx)
		p.reportAndroidDesktop(nil, state)
	}
}

var androidStatusFile struct {
	sync.Mutex
	saved []byte
}

func platformStatus(state proto.DeviceState, connected bool) {
	data, _ := json.Marshal(struct {
		proto.DeviceState
		Online  bool   `json:"online"`
		Version string `json:"version"`
	}{state, connected, version})
	androidStatusFile.Lock()
	defer androidStatusFile.Unlock()
	if !bytes.Equal(androidStatusFile.saved, data) {
		if writeAndroidFile(filepath.Join(androidDir, "run", "status.json"), data, 0600) == nil {
			androidStatusFile.saved = data
		}
	}
}

func platformInfo(ctx context.Context, p *host, args proto.GUIArgs) any {
	return androidPlatformInfo(ctx, p, args, nil)
}

func androidPlatformInfo(ctx context.Context, p *host, args proto.GUIArgs, runtimeStatus *coreRuntimeStatus) any {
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
		*coreRuntimeStatus
		Platform           proto.Platform `json:"platform"`
		OSVersion          string         `json:"os_version"`
		Arch               string         `json:"arch"`
		Root               string         `json:"root_manager"`
		BatteryTemperature *float64       `json:"battery_temp_c,omitempty"`
		LogicalCPUs        int            `json:"logical_cpu_count"`
		Memory             *memoryStatus  `json:"memory,omitempty"`
	}{p.snapshot(), readSystemMetrics(ctx, args), runtimeStatus, proto.Android, osVersion(), runtime.GOARCH, androidRootManager(), temperature, runtime.NumCPU(), deviceMemory()}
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

func refreshAndroidDNS(ctx context.Context) bool {
	output, err := androidCommand(ctx, "getprop")
	if err != nil && androidDNS.Load() != nil {
		return false
	}
	var servers []string
	for _, line := range strings.Split(output, "\n") {
		name, value, ok := strings.Cut(line, "]: [")
		if !ok || (name != "[net.dns1" && name != "[net.dns2") {
			continue
		}
		if ip := net.ParseIP(strings.TrimSuffix(value, "]")); ip != nil {
			servers = append(servers, ip.String())
		}
	}
	servers = append(servers, "223.5.5.5", "8.8.8.8")
	if old := androidDNS.Load(); old != nil && slices.Equal(*old, servers) {
		return false
	}
	androidDNS.Store(&servers)
	return true
}

func configurePlatformTransport() {
	if os.Getenv("SSL_CERT_DIR") == "" {
		_ = os.Setenv("SSL_CERT_DIR", "/system/etc/security/cacerts:/apex/com.android.conscrypt/cacerts")
	}
	refreshAndroidDNS(context.Background())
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

// Compare interface addresses and default routes without volatile route lifetime attributes.
func androidNetworkSnapshot() (string, bool) {
	interfaces, err := net.Interfaces()
	if err != nil {
		return "", false
	}
	var entries []string
	for _, iface := range interfaces {
		if iface.Flags&net.FlagUp == 0 || iface.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, err := iface.Addrs()
		if err != nil {
			return "", false
		}
		for _, addr := range addrs {
			entries = append(entries, fmt.Sprintf("if:%d:%s:%s", iface.Index, iface.Name, addr))
		}
	}
	rib, err := syscall.NetlinkRIB(unix.RTM_GETROUTE, unix.AF_UNSPEC)
	var routes []syscall.NetlinkMessage
	if err == nil {
		routes, _ = syscall.ParseNetlinkMessage(rib)
	}
	for i := range routes {
		msg := &routes[i]
		if msg.Header.Type != unix.RTM_NEWROUTE || len(msg.Data) < unix.SizeofRtMsg ||
			msg.Data[1] != 0 || msg.Data[7] != unix.RTN_UNICAST {
			continue
		}
		attrs, err := syscall.ParseNetlinkRouteAttr(msg)
		if err != nil {
			continue
		}
		parts := []string{fmt.Sprintf("%d:%d", msg.Data[0], msg.Data[4])}
		for _, attr := range attrs {
			switch attr.Attr.Type {
			case unix.RTA_OIF, unix.RTA_GATEWAY, unix.RTA_PRIORITY, unix.RTA_TABLE, unix.RTA_MULTIPATH:
				parts = append(parts, fmt.Sprintf("%d:%x", attr.Attr.Type, attr.Value))
			}
		}
		sort.Strings(parts)
		entries = append(entries, strings.Join(parts, ","))
	}
	sort.Strings(entries)
	return strings.Join(entries, "\n"), true
}

func (p *host) monitorAndroidRoutes(ctx context.Context) {
	changed := make(chan struct{}, 1)
	baseline, valid := androidNetworkSnapshot()
	groups := uint32(unix.RTMGRP_LINK | unix.RTMGRP_IPV4_IFADDR | unix.RTMGRP_IPV6_IFADDR |
		unix.RTMGRP_IPV4_ROUTE | unix.RTMGRP_IPV6_ROUTE)
	go monitorAndroidNetlink(ctx, unix.NETLINK_ROUTE, groups, func(message []byte) {
		for len(message) >= unix.NLMSG_HDRLEN {
			kind := binary.NativeEndian.Uint16(message[4:6])
			switch kind {
			case unix.RTM_NEWLINK, unix.RTM_DELLINK, unix.RTM_NEWADDR, unix.RTM_DELADDR:
				signal(changed)
				return
			case unix.RTM_NEWROUTE, unix.RTM_DELROUTE:
				if len(message) > unix.NLMSG_HDRLEN+1 && message[unix.NLMSG_HDRLEN+1] == 0 {
					signal(changed)
					return
				}
			}
			length := int(binary.NativeEndian.Uint32(message[:4]))
			if length < unix.NLMSG_HDRLEN || length >= len(message) {
				return
			}
			length = (length + 3) &^ 3
			if length > len(message) {
				return
			}
			message = message[length:]
		}
	})
	var lastDNS time.Time
	timer := time.NewTimer(time.Hour)
	timer.Stop()
	defer timer.Stop()
	var pending <-chan time.Time
	for {
		select {
		case <-ctx.Done():
			return
		case <-changed:
			if pending == nil {
				timer.Reset(1800 * time.Millisecond)
				pending = timer.C
			}
		case <-pending:
			pending = nil
			next, ok := androidNetworkSnapshot()
			routesChanged := ok && (!valid || next != baseline)
			if ok {
				baseline, valid = next, true
			}
			dnsChanged := false
			if routesChanged || time.Since(lastDNS) >= 30*time.Second {
				dnsChanged = refreshAndroidDNS(ctx)
				lastDNS = time.Now()
			}
			if routesChanged || dnsChanged {
				musicsource.CloseIdleConnections()
				edgetts.CloseIdleConnections()
				signal(p.wake)
			}
		}
	}
}

func (p *host) monitorAndroidPower(ctx context.Context) {
	supply := make(map[string]string)
	monitorAndroidNetlink(ctx, unix.NETLINK_KOBJECT_UEVENT, 1, func(message []byte) {
		if !bytes.Contains(message, []byte("SUBSYSTEM=power_supply\x00")) {
			return
		}
		var name, state []byte
		for len(message) > 0 {
			var field []byte
			field, message, _ = bytes.Cut(message, []byte{0})
			switch {
			case bytes.HasPrefix(field, []byte("POWER_SUPPLY_NAME=")):
				name = field[len("POWER_SUPPLY_NAME="):]
			case bytes.HasPrefix(field, []byte("POWER_SUPPLY_ONLINE=")):
				state = field
			case state == nil && bytes.HasPrefix(field, []byte("POWER_SUPPLY_STATUS=")):
				status := field[len("POWER_SUPPLY_STATUS="):]
				switch string(status) {
				case "Charging", "Full":
					state = []byte("online")
				case "Discharging", "Not charging":
					state = []byte("offline")
				}
			}
		}
		changed := len(name) > 0 && len(state) > 0 && supply[string(name)] != string(state)
		if changed {
			supply[string(name)] = string(state)
		}
		p.mu.Lock()
		defer p.mu.Unlock()
		if changed || time.Since(p.sampledAt) >= 30*time.Second {
			p.readBattery()
			p.notifyPowerChange()
		}
	})
}

func startPlatform(ctx context.Context, _ context.CancelFunc, _ string, _ bool) (*host, <-chan struct{}) {
	p := newHost(androidDesktop(ctx), "unavailable")
	done := make(chan struct{})
	go p.monitorAndroidRoutes(ctx)
	go p.monitorAndroidPower(ctx)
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
