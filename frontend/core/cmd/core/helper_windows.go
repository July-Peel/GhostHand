package main

import (
	"bufio"
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"log/slog"
	"net"
	"os/exec"
	"path/filepath"
	"syscall"
	"time"
	"unsafe"

	"github.com/Microsoft/go-winio"
	"golang.org/x/sys/windows"

	"ghosthand/launcher/state"
	"ghosthand/proto"
)

type helperProcess struct {
	session  uint32
	waitFn   func() error
	killFn   func() error
	listener net.Listener
	nonce    string
}

func (p *host) superviseHelper(ctx context.Context, path string, events <-chan struct{}) {
	var failuresAt time.Time
	delays := [...]time.Duration{2 * time.Second, 4 * time.Second, 8 * time.Second, 15 * time.Second, 30 * time.Second, time.Minute}
	attempt := 0
	var requested chan error
	defer func() {
		if requested != nil {
			requested <- errors.New("helper supervisor stopped")
		}
	}()
	inDesktopSession := currentProcessSessionID() > 0
	for ctx.Err() == nil {
		var session uint32
		var token windows.Token
		var hasSession bool
		if inDesktopSession {
			session = currentProcessSessionID()
			hasSession = true
		} else {
			session, token, hasSession = interactiveSession()
		}
		desktop := "no_session"
		if hasSession {
			desktop = desktopState(session)
		}
		if desktop != "unlocked" {
			if token != 0 {
				token.Close()
			}
			p.set(desktop, "unavailable")
			if requested != nil {
				requested <- errors.New("interactive desktop session is unavailable or locked")
				requested = nil
			}
			select {
			case <-ctx.Done():
			case <-events:
				attempt = 0
				failuresAt = time.Time{}
			case request := <-p.restart:
				request <- errors.New("interactive desktop session is unavailable or locked")
			}
			continue
		}
		health := "restarting"
		if !failuresAt.IsZero() && time.Since(failuresAt) >= 10*time.Minute {
			health = "unavailable"
		}
		p.set(desktop, health)
		var helper *helperProcess
		var err error
		if inDesktopSession {
			helper, err = launchHelperInCurrentSession(session, path)
		} else {
			helper, err = launchHelper(session, token, path)
			token.Close()
		}
		if err == nil {
			started := time.Now()
			ready, request, runErr := p.watchHelper(ctx, helper, events, requested, inDesktopSession)
			requested = request
			err = runErr
			if ready && time.Since(started) >= 2*time.Minute {
				failuresAt = time.Time{}
				attempt = 0
			}
		}
		if err == nil || ctx.Err() != nil {
			continue
		}
		slog.Warn("helper exited", "error", err)
		if failuresAt.IsZero() {
			failuresAt = time.Now()
		}
		if requested != nil {
			requested <- err
			requested = nil
		}
		p.set("", "restarting")
		delay := delays[attempt]
		attempt = min(attempt+1, len(delays)-1)
		if time.Since(failuresAt) >= 10*time.Minute {
			p.set("", "unavailable")
		}
		timer := time.NewTimer(delay)
		select {
		case <-ctx.Done():
		case <-events:
		case requested = <-p.restart:
			attempt = 0
		case <-timer.C:
		}
		timer.Stop()
	}
}

func launchHelper(session uint32, token windows.Token, path string) (*helperProcess, error) {
	if !filepath.IsAbs(path) {
		return nil, errors.New("Helper path must be absolute")
	}
	user, err := token.GetTokenUser()
	if err != nil {
		return nil, err
	}
	nonce, err := proto.NewToken()
	if err != nil {
		return nil, err
	}
	listener, err := winio.ListenPipe(`\\.\pipe\`+state.PipeName, &winio.PipeConfig{
		SecurityDescriptor: "D:P(A;;GA;;;SY)(A;;0x12019b;;;" + user.User.Sid.String() + ")",
		InputBufferSize:    4096, OutputBufferSize: 4096,
	})
	if err != nil {
		return nil, err
	}
	handle, err := launchElevatedInSession(token, path, nonce)
	if err != nil {
		listener.Close()
		return nil, err
	}
	slog.Info("helper launched", "session", session)
	waitFn := func() error {
		_, err := windows.WaitForSingleObject(handle, windows.INFINITE)
		windows.CloseHandle(handle)
		return err
	}
	killFn := func() error {
		return windows.TerminateProcess(handle, 1)
	}
	return &helperProcess{session: session, waitFn: waitFn, killFn: killFn, listener: listener, nonce: nonce}, nil
}

func launchHelperInCurrentSession(session uint32, path string) (*helperProcess, error) {
	if !filepath.IsAbs(path) {
		return nil, errors.New("Helper path must be absolute")
	}
	user, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		return nil, err
	}
	nonce, err := proto.NewToken()
	if err != nil {
		return nil, err
	}
	listener, err := winio.ListenPipe(`\\.\pipe\`+state.PipeName, &winio.PipeConfig{
		SecurityDescriptor: "D:P(A;;GA;;;SY)(A;;0x12019b;;;" + user.User.Sid.String() + ")",
		InputBufferSize:    4096, OutputBufferSize: 4096,
	})
	if err != nil {
		return nil, err
	}
	cmd := exec.Command(path, "--service", "--pipe", state.PipeName, "--nonce", nonce)
	cmd.Dir = filepath.Dir(path)
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: windows.NORMAL_PRIORITY_CLASS}
	if err := cmd.Start(); err != nil {
		listener.Close()
		return nil, err
	}
	slog.Info("helper launched in current session", "session", session)
	return &helperProcess{
		session:  session,
		waitFn:   cmd.Wait,
		killFn:   func() error { return cmd.Process.Kill() },
		listener: listener,
		nonce:    nonce,
	}, nil
}

func launchElevatedInSession(userToken windows.Token, path, nonce string) (windows.Handle, error) {
	if elevated, ok := elevateUserToken(userToken, true); ok {
		handle, err := startInSession(elevated, path, nonce)
		elevated.Close()
		if err == nil {
			return handle, nil
		}
		slog.Warn("launch helper with UIAccess failed, retrying elevated token without UIAccess", "error", err)
		if plainElevated, ok2 := elevateUserToken(userToken, false); ok2 {
			handle, err = startInSession(plainElevated, path, nonce)
			plainElevated.Close()
			if err == nil {
				return handle, nil
			}
			slog.Warn("launch helper with elevated token failed, falling back to session token", "error", err)
		}
	}
	return startInSession(userToken, path, nonce)
}

func startInSession(token windows.Token, path, nonce string) (windows.Handle, error) {
	var environment *uint16
	if err := windows.CreateEnvironmentBlock(&environment, token, false); err != nil {
		return 0, err
	}
	defer windows.DestroyEnvironmentBlock(environment)
	exe, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return 0, err
	}
	cwd, err := windows.UTF16PtrFromString(filepath.Dir(path))
	if err != nil {
		return 0, err
	}
	args, err := windows.UTF16PtrFromString(windows.ComposeCommandLine([]string{path, "--service", "--pipe", state.PipeName, "--nonce", nonce}))
	if err != nil {
		return 0, err
	}
	desktop, _ := windows.UTF16PtrFromString(`winsta0\default`)
	info := windows.StartupInfo{Cb: uint32(unsafe.Sizeof(windows.StartupInfo{})), Desktop: desktop}
	var process windows.ProcessInformation
	flags := uint32(windows.CREATE_UNICODE_ENVIRONMENT | windows.CREATE_BREAKAWAY_FROM_JOB | windows.NORMAL_PRIORITY_CLASS)
	err = windows.CreateProcessAsUser(token, exe, args, nil, nil, false, flags,
		environment, cwd, &info, &process)
	if err != nil {
		return 0, err
	}
	windows.CloseHandle(process.Thread)
	return process.Process, nil
}

func (p *host) watchHelper(ctx context.Context, h *helperProcess, events <-chan struct{}, request chan error, inDesktopSession bool) (bool, chan error, error) {
	ctx, cancel := context.WithCancel(ctx)
	exit := make(chan error, 1)
	go func() {
		exit <- h.waitFn()
	}()
	waited := false
	stopped := make(chan struct{})
	defer func() {
		defer close(stopped)
		cancel()
		h.listener.Close()
		if !waited {
			_ = h.killFn()
			<-exit
		}
	}()
	registered := make(chan struct{}, 1)
	pipeDone := make(chan error, 1)
	go func() { pipeDone <- h.serve(ctx, p, registered, stopped) }()
	first := time.NewTimer(12 * time.Second)
	defer first.Stop()

	ready := false
	desktop := desktopState(h.session)
	for {
		select {
		case <-ctx.Done():
			return ready, request, nil
		case err := <-exit:
			waited = true
			if err == nil {
				err = errors.New("helper process stopped")
			}
			return ready, request, err
		case err := <-pipeDone:
			return ready, request, err
		case <-first.C:
			return ready, request, errors.New("helper did not register")
		case <-registered:
			first.Stop()
			ready = true
			desktop = desktopState(h.session)
			p.set(desktop, "ready")
			if request != nil {
				request <- nil
				request = nil
			}
		case <-events:
			if inDesktopSession {
				p.set(desktopState(h.session), "")
				continue
			}
			session, token, active := interactiveSession()
			if active {
				token.Close()
			}
			if !active || session != h.session {
				p.set("", "restarting")
				return ready, request, nil
			}
			nextDesktop := desktopState(session)
			if desktop != "unlocked" && nextDesktop == "unlocked" {
				link := p.helperLink()
				if !ready || link == nil || link.session != session {
					p.set(nextDesktop, "restarting")
					return ready, request, nil
				}
				desktop = nextDesktop
				p.set(desktop, "ready")
				continue
			}
			desktop = nextDesktop
			p.set(desktop, "")
		case next := <-p.restart:
			if request != nil {
				request <- errors.New("helper restart already in progress")
			}
			return ready, next, nil
		}
	}
}

type rpcRequest struct {
	Version string `json:"jsonrpc"`
	ID      int    `json:"id"`
	Method  string `json:"method"`
	Params  struct {
		Nonce         string `json:"nonce"`
		Tasks         bool   `json:"tasks"`
		MCP           bool   `json:"mcp"`
		Audio         bool   `json:"audio"`
		AudioQueue    bool   `json:"audio_queue"`
		BrowserBridge bool   `json:"browser_bridge"`
		LockDesktop   bool   `json:"lock_desktop"`
	} `json:"params"`
}

func (h *helperProcess) serve(ctx context.Context, p *host, registered chan struct{}, stopped <-chan struct{}) error {
	for ctx.Err() == nil {
		conn, err := h.listener.Accept()
		if err != nil {
			return err
		}
		stop := context.AfterFunc(ctx, func() { conn.Close() })
		reader := bufio.NewScanner(conn)
		reader.Buffer(make([]byte, 1024), 3*proto.MaxScreenshotSize/2)
		var request rpcRequest
		_ = conn.SetReadDeadline(time.Now().Add(3 * time.Second))
		valid := reader.Scan() && json.Unmarshal(reader.Bytes(), &request) == nil && request.Version == "2.0" &&
			request.Method == "helper.register" && request.ID > 0 &&
			subtle.ConstantTimeCompare([]byte(request.Params.Nonce), []byte(h.nonce)) == 1
		if !valid {
			stop()
			conn.Close()
			continue
		}
		_ = conn.SetWriteDeadline(time.Now().Add(2 * time.Second))
		if err := json.NewEncoder(conn).Encode(map[string]any{"jsonrpc": "2.0", "id": request.ID, "result": true, "idle_heartbeat_sec": 45}); err != nil {
			stop()
			conn.Close()
			return err
		}
		link := &helperLink{conn: conn, done: make(chan struct{}), stopped: stopped,
			waiting: make(map[int]chan captureReply), mcp: request.Params.MCP, audio: request.Params.Audio, audioQueue: request.Params.AudioQueue, browserBridge: request.Params.BrowserBridge,
			lockDesktop: request.Params.LockDesktop, session: h.session}
		if request.Params.Tasks {
			p.overlayMu.Lock()
			p.mu.Lock()
			p.ipc = link
			p.mu.Unlock()
			if p.taskOverlay.Visible {
				_ = link.send(0, "task.overlay", p.taskOverlay, nil)
			}
			p.overlayMu.Unlock()
		}
		signal(registered)
		err = p.readHelper(ctx, link, reader)
		p.mu.Lock()
		if p.ipc == link {
			p.ipc = nil
		}
		p.mu.Unlock()
		close(link.done)
		stop()
		conn.Close()
		p.audioLinkClosed(link)
		return err
	}
	return ctx.Err()
}
