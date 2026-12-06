//go:build android || (linux && android_agent)

package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"ghosthand/proto"
	"golang.org/x/sys/unix"
)

const androidAccessibility = androidPackage + "/.service.GhostHandAccessibilityService"
const androidForeground = androidPackage + "/.service.KeepAliveForegroundService"
const androidHelperDir = "/data/user_de/0/" + androidPackage
const androidIPCFile = "ghosthand-ipc.json"

func androidHelperUID() (uint32, error) {
	var stat unix.Stat_t
	if err := unix.Lstat(androidHelperDir, &stat); err != nil {
		return 0, err
	}
	if stat.Mode&unix.S_IFMT != unix.S_IFDIR || stat.Uid < 10000 {
		return 0, errors.New("invalid Android helper directory")
	}
	return stat.Uid, nil
}

func openAndroidHelperDir(uid uint32) (int, error) {
	dir, err := unix.Open(androidHelperDir, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC|unix.O_NOFOLLOW, 0)
	if err != nil {
		return -1, err
	}
	var stat unix.Stat_t
	if err := unix.Fstat(dir, &stat); err != nil {
		unix.Close(dir)
		return -1, err
	}
	if stat.Uid != uid {
		unix.Close(dir)
		return -1, errors.New("Android helper UID changed")
	}
	return dir, nil
}

func androidSELinuxLabel(fd int) ([]byte, error) {
	var label [1024]byte
	size, err := unix.Fgetxattr(fd, "security.selinux", label[:])
	if err != nil {
		return nil, err
	}
	if size == 0 {
		return nil, errors.New("empty Android SELinux label")
	}
	return label[:size], nil
}

func androidIPCData(port int, nonce string) []byte {
	data, _ := json.Marshal(map[string]any{"port": port, "nonce": nonce})
	return data
}

func validAndroidIPC(uid uint32, port int, nonce string) bool {
	dir, err := openAndroidHelperDir(uid)
	if err != nil {
		return false
	}
	defer unix.Close(dir)
	fd, err := unix.Openat(dir, androidIPCFile, unix.O_RDONLY|unix.O_NONBLOCK|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return false
	}
	file := os.NewFile(uintptr(fd), androidIPCFile)
	defer file.Close()
	var stat unix.Stat_t
	if unix.Fstat(fd, &stat) != nil || stat.Mode&(unix.S_IFMT|07777) != unix.S_IFREG|0600 || stat.Uid != uid || stat.Gid != uid {
		return false
	}
	parentLabel, dirErr := androidSELinuxLabel(dir)
	fileLabel, fileErr := androidSELinuxLabel(fd)
	if dirErr != nil || fileErr != nil || !bytes.Equal(parentLabel, fileLabel) {
		return false
	}
	expected := androidIPCData(port, nonce)
	data, err := io.ReadAll(io.LimitReader(file, int64(len(expected)+1)))
	return err == nil && bytes.Equal(data, expected)
}

func publishAndroidIPC(ctx context.Context, uid uint32, port int, nonce string) error {
	// Use a directory descriptor so a package-controlled path cannot redirect a root write.
	dir, err := openAndroidHelperDir(uid)
	if err != nil {
		return err
	}
	defer unix.Close(dir)
	id, err := proto.NewID()
	if err != nil {
		return err
	}
	temp := ".ghosthand-ipc-" + id
	fd, err := unix.Openat(dir, temp, unix.O_WRONLY|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0600)
	if err != nil {
		return err
	}
	defer unix.Unlinkat(dir, temp, 0)
	file := os.NewFile(uintptr(fd), temp)
	defer file.Close()
	_, writeErr := file.Write(androidIPCData(port, nonce))
	if err := errors.Join(writeErr, unix.Fchown(fd, int(uid), int(uid)), unix.Fchmod(fd, 0600)); err != nil {
		return err
	}
	label, err := androidSELinuxLabel(dir)
	if err != nil {
		slog.Warn("read Android IPC directory SELinux label", "error", err)
		return err
	}
	if err := unix.Fsetxattr(fd, "security.selinux", label, 0); err != nil {
		slog.Warn("set Android IPC SELinux label", "error", err)
		target := fmt.Sprintf("/proc/%d/fd/%d", os.Getpid(), fd)
		output, fallbackErr := androidCommand(ctx, "chcon", strings.TrimRight(string(label), "\x00"), target)
		if fallbackErr != nil {
			return fmt.Errorf("set Android IPC SELinux label: %w (%s)", fallbackErr, output)
		}
	}
	actual, err := androidSELinuxLabel(fd)
	if err != nil || !bytes.Equal(actual, label) {
		return errors.New("Android IPC file did not retain the app SELinux label")
	}
	if err := file.Sync(); err != nil {
		return err
	}
	return unix.Renameat(dir, temp, dir, androidIPCFile)
}

func androidPeerUID(conn *net.UnixConn) (uint32, error) {
	raw, err := conn.SyscallConn()
	if err != nil {
		return 0, err
	}
	var cred *unix.Ucred
	var credErr error
	if err := raw.Control(func(fd uintptr) {
		cred, credErr = unix.GetsockoptUcred(int(fd), unix.SOL_SOCKET, unix.SO_PEERCRED)
	}); err != nil {
		return 0, err
	}
	if credErr != nil {
		return 0, credErr
	}
	return cred.Uid, nil
}

func androidProof(nonce, role, challenge string) string {
	mac := hmac.New(sha256.New, []byte(nonce))
	_, _ = mac.Write([]byte(role + ":" + challenge))
	return hex.EncodeToString(mac.Sum(nil))
}

func (p *host) acceptAndroidHelper(ctx context.Context, conn net.Conn, nonce string) {
	defer conn.Close()
	stop := context.AfterFunc(ctx, func() { _ = conn.Close() })
	defer stop()
	uid, err := androidHelperUID()
	var peerUID any = "loopback"
	reject := func(reason string, err error) {
		slog.Warn("Android IPC registration rejected", "peer_uid", peerUID, "expected_uid", uid, "reason", reason, "error", err)
	}
	if err != nil {
		reject("helper directory unavailable", err)
		return
	}
	local, isUnix := conn.(*net.UnixConn)
	if isUnix {
		actual, err := androidPeerUID(local)
		peerUID = actual
		if err != nil || actual != uid {
			reject("unexpected Unix peer UID", err)
			return
		}
	}
	_ = conn.SetDeadline(time.Now().Add(3 * time.Second))
	reader := bufio.NewScanner(conn)
	reader.Buffer(make([]byte, 1024), proto.MaxToolDataSize+65536)
	var frame struct {
		Version string          `json:"jsonrpc"`
		ID      int             `json:"id"`
		Method  string          `json:"method"`
		Params  json.RawMessage `json:"params"`
	}
	if !reader.Scan() || json.Unmarshal(reader.Bytes(), &frame) != nil ||
		frame.Version != "2.0" || frame.Method != "helper.register" || frame.ID <= 0 {
		reject("invalid registration frame", reader.Err())
		return
	}
	var registration struct {
		Challenge  string
		Proof      string
		Android    bool
		Tasks      bool
		MCP        bool
		Audio      bool
		AudioQueue bool `json:"audio_queue"`
		Ready      bool `json:"accessibility_ready"`
	}
	if json.Unmarshal(frame.Params, &registration) != nil || !registration.Android || !registration.Tasks {
		reject("unsupported registration capabilities", nil)
		return
	}
	if len(registration.Challenge) != 64 || !hmac.Equal([]byte(registration.Proof), []byte(androidProof(nonce, "helper", registration.Challenge))) {
		reject("invalid registration proof", nil)
		return
	}
	_ = conn.SetDeadline(time.Time{})
	done := make(chan struct{})
	link := &helperLink{conn: conn, done: done, stopped: done, waiting: make(map[int]chan captureReply), android: true, audio: registration.Audio, audioQueue: registration.AudioQueue, mcp: registration.MCP}
	link.accessibility.Store(registration.Ready)
	defer func() { close(done); p.audioLinkClosed(link) }()
	proof := androidProof(nonce, "core", registration.Challenge)
	if err := link.send(frame.ID, "", nil, map[string]any{"ok": true, "proof": proof, "idle_heartbeat_sec": 45, "screen_off_heartbeat_sec": 90, "accessibility_heartbeat": true}); err != nil {
		reject("registration reply failed", err)
		return
	}
	p.overlayMu.Lock()
	p.mu.Lock()
	previous := p.ipc
	p.ipc = link
	p.helper = "unavailable"
	if link.supportsMCP() {
		p.helper = "ready"
	}
	p.mu.Unlock()
	signal(p.changed)
	signal(p.sessionEvents)
	if p.taskOverlay.Visible {
		_ = link.send(0, "task.overlay", p.taskOverlay, nil)
	}
	p.overlayMu.Unlock()
	if previous != nil {
		_ = previous.conn.Close()
	}
	readErr := p.readHelper(ctx, link, reader)
	p.mu.Lock()
	disconnected := p.ipc == link
	if disconnected {
		p.ipc = nil
		p.helper = "restarting"
	}
	p.mu.Unlock()
	if disconnected {
		signal(p.changed)
		if ctx.Err() == nil {
			slog.Warn("Android IPC disconnected", "peer_uid", peerUID, "error", readErr)
		}
		signal(p.sessionEvents)
	}
}

func androidHelperEnabled(ctx context.Context) bool {
	enabled, err := androidCommand(ctx, "settings", "--user", "0", "get", "secure", "accessibility_enabled")
	if err != nil || enabled != "1" {
		return false
	}
	services, err := androidAccessibilityServices(ctx)
	if err != nil {
		return false
	}
	for _, part := range services {
		if isAndroidAccessibility(part) {
			return true
		}
	}
	return false
}

func runAndroidHelperCommand(args []string) (bool, error) {
	if len(args) != 1 || (args[0] != "--prepare-android-helper" && args[0] != "--enable-android-accessibility") {
		return false, nil
	}
	if os.Geteuid() != 0 {
		return true, errors.New("Android helper setup requires root")
	}
	if _, err := androidHelperUID(); err != nil {
		return true, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	ensureAndroidHelperPermissions(ctx)
	return true, configureAccessibility(ctx, false, args[0] == "--enable-android-accessibility")
}

func ensureAndroidHelperPermissions(ctx context.Context) {
	sdk, _ := strconv.Atoi(getprop("ro.build.version.sdk"))
	commands := [][]string{
		{"appops", "set", "--user", "0", androidPackage, "SYSTEM_ALERT_WINDOW", "allow"},
		{"appops", "set", "--user", "0", androidPackage, "RUN_ANY_IN_BACKGROUND", "allow"},
		{"dumpsys", "deviceidle", "whitelist", "+" + androidPackage},
	}
	if sdk >= 33 {
		commands = append(commands,
			[]string{"appops", "set", "--user", "0", androidPackage, "ACCESS_RESTRICTED_SETTINGS", "allow"},
			[]string{"pm", "grant", "--user", "0", androidPackage, "android.permission.POST_NOTIFICATIONS"})
	}
	for _, args := range commands {
		if output, err := androidCommand(ctx, args[0], args[1:]...); err != nil {
			slog.Warn("Android helper permission setup", "command", strings.Join(args, " "), "output", output, "error", err)
		}
	}
}

func isAndroidAccessibility(service string) bool {
	return service == androidAccessibility || service == androidPackage+"/"+androidPackage+".service.GhostHandAccessibilityService"
}

func androidAccessibilityServices(ctx context.Context) ([]string, error) {
	value, err := androidCommand(ctx, "settings", "--user", "0", "get", "secure", "enabled_accessibility_services")
	if err != nil {
		return nil, fmt.Errorf("read Android accessibility services: %s: %w", value, err)
	}
	var result []string
	seen := make(map[string]bool)
	for _, entry := range strings.Split(value, ":") {
		if isAndroidAccessibility(entry) {
			entry = androidAccessibility
		}
		if entry != "" && entry != "null" && !seen[entry] {
			result = append(result, entry)
			seen[entry] = true
		}
	}
	return result, nil
}

func setAndroidAccessibilitySetting(ctx context.Context, key, value string) error {
	output, err := androidCommand(ctx, "settings", "--user", "0", "put", "secure", key, value)
	if err != nil {
		return fmt.Errorf("set Android %s: %s: %w", key, output, err)
	}
	return nil
}

func ensureAccessibilityEnabled(ctx context.Context, forceRebind bool) error {
	return configureAccessibility(ctx, forceRebind, false)
}

func configureAccessibility(ctx context.Context, forceRebind, explicitEnable bool) error {
	const serviceList = "enabled_accessibility_services"
	if err := os.MkdirAll(androidDir, 0700); err != nil {
		return err
	}
	marker := filepath.Join(androidDir, "accessibility-provisioned")
	lock, err := os.OpenFile(marker+".lock", os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		return err
	}
	defer lock.Close()
	lockCtx := ctx
	if explicitEnable {
		var cancel context.CancelFunc
		lockCtx, cancel = context.WithTimeout(ctx, 5*time.Second)
		defer cancel()
	}
	for {
		if err := lockCtx.Err(); err != nil {
			return err
		}
		err := unix.Flock(int(lock.Fd()), unix.LOCK_EX|unix.LOCK_NB)
		if err == nil {
			break
		}
		if !errors.Is(err, unix.EWOULDBLOCK) {
			return err
		}
		if !explicitEnable {
			return nil
		}
		select {
		case <-lockCtx.Done():
			return lockCtx.Err()
		case <-time.After(100 * time.Millisecond):
		}
	}
	list, err := androidAccessibilityServices(ctx)
	if err != nil {
		return err
	}
	var others []string
	var listed bool
	for _, service := range list {
		if isAndroidAccessibility(service) {
			listed = true
		} else {
			others = append(others, service)
		}
	}
	_, markerErr := os.Stat(marker)
	if markerErr != nil && !errors.Is(markerErr, os.ErrNotExist) {
		return markerErr
	}
	firstSetup := errors.Is(markerErr, os.ErrNotExist)
	if !explicitEnable && !firstSetup && !listed {
		// Respect removal in Android's accessibility settings after initial provisioning.
		return nil
	}
	active, err := androidCommand(ctx, "settings", "--user", "0", "get", "secure", "accessibility_enabled")
	if err != nil {
		return err
	}
	if forceRebind && listed && active == "1" && !explicitEnable {
		if err := setAndroidAccessibilitySetting(ctx, serviceList, strings.Join(others, ":")); err != nil {
			return err
		}
		timer := time.NewTimer(time.Second)
		defer timer.Stop()
		select {
		case <-timer.C:
		case <-ctx.Done():
		}
		// Always restore the service after removing it, including on Core shutdown.
		restore, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		current, err := androidAccessibilityServices(restore)
		if err != nil {
			return err
		}
		for _, item := range current {
			if isAndroidAccessibility(item) {
				return nil
			}
		}
		if err := setAndroidAccessibilitySetting(restore, serviceList, strings.Join(append(current, androidAccessibility), ":")); err != nil {
			return err
		}
		return setAndroidAccessibilitySetting(restore, "accessibility_enabled", "1")
	}
	if !listed {
		if err := setAndroidAccessibilitySetting(ctx, serviceList, strings.Join(append(list, androidAccessibility), ":")); err != nil {
			return err
		}
	}
	if (firstSetup || explicitEnable) && active != "1" {
		if err := setAndroidAccessibilitySetting(ctx, "accessibility_enabled", "1"); err != nil {
			return err
		}
	}
	if firstSetup {
		return writeAndroidFile(marker, []byte("1\n"), 0600)
	}
	return nil
}

func startAndroidForeground(ctx context.Context) error {
	output, err := androidCommand(ctx, "am", "start-foreground-service", "--user", "0", "-n", androidForeground)
	if err != nil || strings.Contains(output, "Error:") {
		return fmt.Errorf("启动 Android 执行器: %s (command error: %v)", output, err)
	}
	return nil
}

func stopAndroidHelperProcess(ctx context.Context) error {
	uid, err := androidHelperUID()
	if err != nil {
		return err
	}
	pids, err := androidCommand(ctx, "pidof", androidPackage)
	if err != nil {
		return nil
	} // The app may have exited already.
	for _, value := range strings.Fields(pids) {
		pid, err := strconv.Atoi(value)
		if err != nil || pid <= 1 {
			continue
		}
		dir := filepath.Join("/proc", value)
		status, err := os.ReadFile(filepath.Join(dir, "status"))
		if err != nil {
			continue
		}
		matchesUID := false
		for _, line := range strings.Split(string(status), "\n") {
			if value, ok := strings.CutPrefix(line, "Uid:"); ok {
				fields := strings.Fields(value)
				matchesUID = len(fields) > 0 && fields[0] == strconv.FormatUint(uint64(uid), 10)
				break
			}
		}
		if !matchesUID {
			continue
		}
		data, err := os.ReadFile(filepath.Join(dir, "cmdline"))
		if err != nil || string(bytes.SplitN(data, []byte{0}, 2)[0]) != androidPackage {
			continue
		}
		if err := unix.Kill(pid, unix.SIGKILL); err != nil && !errors.Is(err, unix.ESRCH) {
			return err
		}
	}
	return nil
}

func restartAndroidHelper(ctx context.Context, p *host) error {
	if err := stopAndroidHelperProcess(ctx); err != nil {
		return err
	}
	if link := p.helperLink(); link != nil {
		_ = link.conn.Close()
	}
	p.set("", "restarting")
	return startAndroidForeground(ctx)
}

func (p *host) superviseAndroidHelper(ctx context.Context) {
	runDir := filepath.Join(androidDir, "run")
	if err := os.MkdirAll(runDir, 0700); err != nil {
		slog.Warn("create Android helper runtime directory", "error", err)
		return
	}
	lock, err := os.OpenFile(filepath.Join(runDir, "helper.lock"), os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		slog.Warn("open Android helper supervisor lock", "error", err)
		return
	}
	defer lock.Close()
	if err := unix.Flock(int(lock.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		slog.Warn("acquire Android helper supervisor lock", "error", err)
		return
	}
	nonce, err := proto.NewToken()
	if err != nil {
		slog.Warn("Android IPC token failed", "error", err)
		return
	}
	listeners := make([]net.Listener, 0, 2)
	if local, err := net.Listen("unix", "@ghosthand-core"); err == nil {
		listeners = append(listeners, local)
	} else {
		slog.Warn("Android Unix IPC unavailable", "error", err)
	}
	port := 0
	if tcp, err := net.Listen("tcp4", "127.0.0.1:0"); err == nil {
		port = tcp.Addr().(*net.TCPAddr).Port
		listeners = append(listeners, tcp)
	} else {
		slog.Warn("Android loopback IPC unavailable", "error", err)
	}
	if len(listeners) == 0 {
		return
	}
	var connections sync.WaitGroup
	slots := make(chan struct{}, 8)
	for _, listener := range listeners {
		connections.Add(1)
		go func() {
			defer connections.Done()
			for {
				conn, err := listener.Accept()
				if err != nil {
					return
				}
				select {
				case slots <- struct{}{}:
					connections.Add(1)
					go func() { defer connections.Done(); defer func() { <-slots }(); p.acceptAndroidHelper(ctx, conn, nonce) }()
				default:
					_ = conn.Close()
				}
			}
		}()
	}
	defer func() {
		for _, listener := range listeners {
			_ = listener.Close()
		}
		connections.Wait()
	}()
	var unavailableSince time.Time
	var nextLaunch time.Time
	var nextPermission time.Time
	var nextRebind time.Time
	var unboundSince time.Time
	delays := [...]time.Duration{3 * time.Second, 6 * time.Second, 15 * time.Second, 30 * time.Second, time.Minute, 5 * time.Minute}
	attempt := 0
	timer := time.NewTimer(time.Hour)
	timer.Stop()
	defer timer.Stop()
	var retry <-chan time.Time
	schedule := func() {
		timer.Stop()
		retry = nil
		if link := p.helperLink(); link != nil && link.supportsMCP() {
			unavailableSince, unboundSince, nextLaunch = time.Time{}, time.Time{}, time.Time{}
			attempt = 0
			return
		}
		delay := delays[min(attempt, len(delays)-1)]
		if p.desktopState() == "screen_off" && attempt >= 4 {
			delay = delays[len(delays)-1]
		}
		attempt = min(attempt+1, len(delays)-1)
		timer.Reset(delay)
		retry = timer.C
	}
	tick := func() {
		link := p.helperLink()
		if link != nil && link.supportsMCP() {
			unavailableSince, unboundSince, nextLaunch = time.Time{}, time.Time{}, time.Time{}
			return
		}
		uid, err := androidHelperUID()
		if err != nil {
			unboundSince = time.Time{}
			p.set("", "unavailable")
			return
		}
		now := time.Now()
		if !now.Before(nextPermission) {
			nextPermission = now.Add(45 * time.Second)
			ensureAndroidHelperPermissions(ctx)
			if err := ensureAccessibilityEnabled(ctx, false); err != nil {
				slog.Warn("enable Android accessibility", "error", err)
			}
		}
		if link == nil && !validAndroidIPC(uid, port, nonce) {
			if err := publishAndroidIPC(ctx, uid, port, nonce); err != nil {
				slog.Warn("publish Android IPC endpoint", "error", err)
			}
		}
		if link != nil {
			unavailableSince = time.Time{}
			if unboundSince.IsZero() {
				unboundSince = now
			}
			p.overlayMu.Lock()
			taskPaused := p.taskOverlay.Visible && p.taskOverlay.State == "paused"
			p.overlayMu.Unlock()
			if !taskPaused && now.Sub(unboundSince) >= 15*time.Second && !now.Before(nextRebind) && androidHelperEnabled(ctx) {
				nextRebind = now.Add(45 * time.Second)
				if err := ensureAccessibilityEnabled(ctx, true); err != nil {
					slog.Warn("rebind Android accessibility", "error", err)
				}
			}
			return
		}
		unboundSince = time.Time{}
		if time.Now().Before(nextLaunch) {
			return
		}
		if unavailableSince.IsZero() {
			unavailableSince = time.Now()
		}
		state := "restarting"
		delay := 3 * time.Second
		if time.Since(unavailableSince) >= 10*time.Minute {
			state = "unavailable"
			delay = time.Minute
		}
		p.set("", state)
		if err := startAndroidForeground(ctx); err != nil {
			slog.Warn("Android helper start", "error", err)
		}
		nextLaunch = time.Now().Add(delay)
	}
	tick()
	schedule()
	for {
		select {
		case <-ctx.Done():
			return
		case <-retry:
			tick()
		case <-p.sessionEvents:
			tick()
		case reply := <-p.restart:
			attempt = 0
			nextLaunch = time.Time{}
			reply <- restartAndroidHelper(ctx, p)
		}
		schedule()
	}
}
