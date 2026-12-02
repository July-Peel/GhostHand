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

func publishAndroidIPC(ctx context.Context, uid uint32, port int, nonce string) error {
	// Use a directory descriptor so a package-controlled path cannot redirect a root write.
	dir, err := unix.Open(androidHelperDir, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC|unix.O_NOFOLLOW, 0)
	if err != nil {
		return err
	}
	defer unix.Close(dir)
	var stat unix.Stat_t
	if err := unix.Fstat(dir, &stat); err != nil {
		return err
	}
	if stat.Uid != uid {
		return errors.New("Android helper UID changed")
	}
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
	data, _ := json.Marshal(map[string]any{"port": port, "nonce": nonce})
	_, writeErr := file.Write(data)
	var label [256]byte
	if size, err := unix.Fgetxattr(dir, "security.selinux", label[:]); err == nil && size > 0 {
		_ = unix.Fsetxattr(fd, "security.selinux", label[:size], 0)
	}
	if err := errors.Join(writeErr, unix.Fchown(fd, int(uid), int(uid)), file.Sync(), file.Close()); err != nil {
		return err
	}
	if err := unix.Renameat(dir, temp, dir, androidIPCFile); err != nil {
		return err
	}
	_, _ = androidCommand(ctx, "restorecon", filepath.Join(androidHelperDir, androidIPCFile))
	return nil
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
	if err != nil {
		return
	}
	local, isUnix := conn.(*net.UnixConn)
	if isUnix {
		actual, err := androidPeerUID(local)
		if err != nil || actual != uid {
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
		return
	}
	var registration struct {
		Challenge string
		Proof     string
		Android   bool
		Tasks     bool
		MCP       bool
		Ready     bool `json:"accessibility_ready"`
	}
	if json.Unmarshal(frame.Params, &registration) != nil || !registration.Android || !registration.Tasks {
		return
	}
	if len(registration.Challenge) != 64 || !hmac.Equal([]byte(registration.Proof), []byte(androidProof(nonce, "helper", registration.Challenge))) {
		return
	}
	_ = conn.SetDeadline(time.Time{})
	done := make(chan struct{})
	link := &helperLink{conn: conn, done: done, stopped: done, waiting: make(map[int]chan captureReply), android: true, mcp: registration.MCP && registration.Ready}
	defer close(done)
	proof := androidProof(nonce, "core", registration.Challenge)
	if err := link.send(frame.ID, "", nil, map[string]any{"ok": true, "proof": proof}); err != nil {
		return
	}
	p.overlayMu.Lock()
	p.mu.Lock()
	previous := p.ipc
	p.ipc = link
	p.helper = "unavailable"
	if link.mcp {
		p.helper = "ready"
	}
	p.mu.Unlock()
	signal(p.changed)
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
		var timeout net.Error
		if errors.As(readErr, &timeout) && timeout.Timeout() && androidHelperEnabled(ctx) {
			_ = stopAndroidHelperProcess(ctx)
		}
		signal(p.sessionEvents)
	}
}

func androidHelperEnabled(ctx context.Context) bool {
	enabled, err := androidCommand(ctx, "settings", "--user", "0", "get", "secure", "accessibility_enabled")
	if err != nil || enabled != "1" {
		return false
	}
	value, err := androidCommand(ctx, "settings", "--user", "0", "get", "secure", "enabled_accessibility_services")
	if err != nil {
		return false
	}
	for _, part := range strings.Split(value, ":") {
		if part == androidAccessibility || part == androidPackage+"/"+androidPackage+".service.GhostHandAccessibilityService" {
			return true
		}
	}
	return false
}

func startAndroidForeground(ctx context.Context) error {
	if !androidHelperEnabled(ctx) {
		return errors.New("请在 Android 无障碍设置中启用 GhostHand 执行器")
	}
	output, err := androidCommand(ctx, "am", "start-foreground-service", "--user", "0", "-n", androidForeground)
	if err != nil || strings.Contains(output, "Error:") {
		return fmt.Errorf("启动 Android 执行器: %s", output)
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
	if !androidHelperEnabled(ctx) {
		return errors.New("请在 Android 无障碍设置中启用 GhostHand 执行器")
	}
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
	var provisioned uint32
	var unavailableSince time.Time
	var nextLaunch time.Time
	ticker := time.NewTicker(3 * time.Second)
	defer ticker.Stop()
	tick := func() {
		uid, err := androidHelperUID()
		if err != nil {
			provisioned = 0
			p.set("", "unavailable")
			return
		}
		if uid != provisioned {
			if err := publishAndroidIPC(ctx, uid, port, nonce); err != nil {
				slog.Warn("publish Android IPC endpoint", "error", err)
				return
			}
			provisioned = uid
		}
		if link := p.helperLink(); link != nil && link.mcp {
			unavailableSince = time.Time{}
			return
		}
		if time.Now().Before(nextLaunch) {
			return
		}
		if unavailableSince.IsZero() {
			unavailableSince = time.Now()
		}
		if !androidHelperEnabled(ctx) {
			p.set("", "unavailable")
			nextLaunch = time.Now().Add(10 * time.Second)
			return
		}
		state := "restarting"
		delay := 3 * time.Second
		if time.Since(unavailableSince) >= 10*time.Minute {
			state = "unavailable"
			delay = time.Minute
		}
		p.set("", state)
		if err := startAndroidForeground(ctx); err != nil {
			slog.Debug("Android helper start", "error", err)
		}
		nextLaunch = time.Now().Add(delay)
	}
	tick()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			tick()
		case <-p.sessionEvents:
			nextLaunch = time.Time{}
			tick()
		case reply := <-p.restart:
			reply <- restartAndroidHelper(ctx, p)
		}
	}
}
