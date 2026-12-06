package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"net"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"ghosthand/proto"
)

type taskOverlay struct {
	proto.TaskDisplay
	Visible bool `json:"visible"`
}

type overlayControl struct {
	proto.TaskRef
	Action string `json:"action"`
}

type helperLink struct {
	conn          net.Conn
	stopped       <-chan struct{}
	done          chan struct{}
	writeMu       sync.Mutex
	mu            sync.Mutex
	next          int
	waiting       map[int]chan captureReply
	android       bool
	audio         bool
	audioQueue    bool
	mcp           bool
	accessibility atomic.Bool
	browserBridge bool
	lockDesktop   bool
	session       uint32
}

func (l *helperLink) supportsMCP() bool {
	return l.mcp && (!l.android || l.accessibility.Load())
}

type helperAudioEvent struct {
	link  *helperLink
	state proto.AudioState
}

func (p *host) audioLinkClosed(link *helperLink) {
	p.mu.Lock()
	onDisconnect := p.audioDisconnected
	p.mu.Unlock()
	if onDisconnect != nil {
		onDisconnect(link)
	}
}

type captureReply struct {
	JPEG  []byte          `json:"jpeg,omitempty"`
	Data  json.RawMessage `json:"data,omitempty"`
	Error string          `json:"error,omitempty"`
}

type helperFrame struct {
	Version string `json:"jsonrpc"`
	ID      int    `json:"id,omitempty"`
	Method  string `json:"method,omitempty"`
	Params  any    `json:"params,omitempty"`
	Result  any    `json:"result,omitempty"`
}

func (l *helperLink) send(id int, method string, params, result any) error {
	l.writeMu.Lock()
	defer l.writeMu.Unlock()
	_ = l.conn.SetWriteDeadline(time.Now().Add(time.Second))
	return json.NewEncoder(l.conn).Encode(helperFrame{Version: "2.0", ID: id, Method: method, Params: params, Result: result})
}

func (p *host) helperLink() *helperLink {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.ipc
}

func (p *host) overlay(update taskOverlay) {
	p.overlayMu.Lock()
	defer p.overlayMu.Unlock()
	if update.Visible {
		if p.taskOverlay.TaskID == update.TaskID && p.taskOverlay.State == proto.Cancelling && update.State != proto.Cancelling {
			return
		}
		p.taskOverlay = update
	} else if p.taskOverlay.TaskID == update.TaskID {
		p.taskOverlay = taskOverlay{}
	}
	if ipc := p.helperLink(); ipc != nil {
		_ = ipc.send(0, "task.overlay", update, nil)
	}
}

func (p *host) markOverlayCancelling(task string) {
	p.overlayMu.Lock()
	defer p.overlayMu.Unlock()
	if p.taskOverlay.TaskID == task {
		p.taskOverlay.State = proto.Cancelling
		if ipc := p.helperLink(); ipc != nil {
			_ = ipc.send(0, "task.overlay", p.taskOverlay, nil)
		}
	}
}

func (p *host) forceHelper() {
	if ipc := p.helperLink(); ipc != nil {
		// The supervisor treats a broken pipe as a failed Helper and terminates its process.
		_ = ipc.conn.Close()
	}
}

func (p *host) captureWithHelper(ctx context.Context, task string) ([]byte, error) {
	result, err := p.callHelper(ctx, task, "screen.capture", proto.TaskRef{TaskID: task})
	if err != nil {
		return nil, err
	}
	if len(result.JPEG) == 0 || len(result.JPEG) > proto.MaxScreenshotSize {
		return nil, taskFailure{proto.ErrInternal, errors.New("invalid screenshot response")}
	}
	return result.JPEG, nil
}

func (p *host) callHelper(ctx context.Context, task, method string, params any) (captureReply, error) {
	return p.callHelperSession(ctx, 0, task, method, params)
}

func (p *host) callHelperSession(ctx context.Context, session uint32, task, method string, params any) (captureReply, error) {
	if err := ctx.Err(); err != nil {
		return captureReply{}, err
	}
	audio := strings.HasPrefix(method, "audio.")
	snapshot := p.snapshot()
	if snapshot.DesktopState != "unlocked" && !strings.HasPrefix(method, "overlay.") && !audio {
		return captureReply{}, taskFailure{proto.ErrDesktopLocked, errors.New("desktop is locked or unavailable")}
	}
	ipc := p.helperLink()
	if ipc == nil || (session != 0 && ipc.session != session) {
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, errors.New("Helper unavailable")}
	}
	return p.callHelperLink(ctx, ipc, task, method, params)
}

func (p *host) callHelperLink(ctx context.Context, ipc *helperLink, task, method string, params any) (captureReply, error) {
	if err := ctx.Err(); err != nil {
		return captureReply{}, err
	}
	if ipc == nil {
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, errors.New("Helper unavailable")}
	}
	select {
	case <-ipc.done:
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, errors.New("Helper disconnected")}
	default:
	}
	audio := strings.HasPrefix(method, "audio.")
	if audio && !ipc.audio {
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, errors.New("Helper 需要升级以支持音频播放")}
	}
	if method == "mcp.call" && !ipc.supportsMCP() {
		return captureReply{}, taskFailure{proto.ErrCapUnsupported, errors.New("当前执行器不支持 AI 工具")}
	}
	if strings.HasPrefix(method, "browser.") && !ipc.browserBridge {
		return captureReply{}, taskFailure{proto.ErrCapUnsupported, errors.New("Windows Helper 需要升级以管理浏览器扩展")}
	}
	if method == "desktop.lock" && !ipc.lockDesktop {
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, errors.New("Windows Helper 需要升级以锁定桌面")}
	}
	reply := make(chan captureReply, 1)
	ipc.mu.Lock()
	ipc.next++
	id := ipc.next
	ipc.waiting[id] = reply
	ipc.mu.Unlock()
	defer func() {
		ipc.mu.Lock()
		delete(ipc.waiting, id)
		ipc.mu.Unlock()
	}()
	ref := proto.TaskRef{TaskID: task}
	if err := ipc.send(id, method, params, nil); err != nil {
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, err}
	}
	select {
	case <-ctx.Done():
		if audio {
			return captureReply{}, ctx.Err()
		}
		_ = ipc.send(0, "screen.cancel", ref, nil)
		timeout := time.NewTimer(10 * time.Second)
		defer timeout.Stop()
		select {
		case <-reply:
			return captureReply{}, ctx.Err()
		case <-ipc.done:
		case <-timeout.C:
			_ = ipc.conn.Close()
		}
		ipc.waitStopped()
		return captureReply{}, ctx.Err()
	case <-ipc.done:
		if !audio {
			ipc.waitStopped()
		}
		if err := ctx.Err(); err != nil {
			return captureReply{}, err
		}
		return captureReply{}, taskFailure{proto.ErrHelperUnavailable, errors.New("Helper disconnected")}
	case result := <-reply:
		if err := ctx.Err(); err != nil {
			return captureReply{}, err
		}
		if result.Error != "" {
			code := proto.ErrInternal
			switch result.Error {
			case "E_DESKTOP_LOCKED":
				code = proto.ErrDesktopLocked
			case "E_TIMEOUT":
				code = proto.ErrTimeout
			case "E_CAP_UNSUPPORTED":
				code = proto.ErrCapUnsupported
			case "E_BUSY":
				code = proto.ErrBusy
			case "E_CANCELLED":
				return captureReply{}, context.Canceled
			}
			return captureReply{}, taskFailure{code, errors.New(result.Error)}
		}
		return result, nil
	}
}

func (l *helperLink) waitStopped() {
	timeout := time.NewTimer(2 * time.Second)
	defer timeout.Stop()
	select {
	case <-l.stopped:
	case <-timeout.C:
	}
}

func (p *host) readHelper(ctx context.Context, link *helperLink, reader *bufio.Scanner) error {
	const heartbeatTimeout = 150 * time.Second
	deadline := time.Now().Add(heartbeatTimeout)
	for {
		var frame struct {
			Version string          `json:"jsonrpc"`
			ID      int             `json:"id"`
			Method  string          `json:"method"`
			Params  json.RawMessage `json:"params"`
			Result  json.RawMessage `json:"result"`
		}
		_ = link.conn.SetReadDeadline(deadline)
		if !reader.Scan() {
			if err := reader.Err(); err != nil {
				return err
			}
			return errors.New("helper heartbeat stopped")
		}
		if json.Unmarshal(reader.Bytes(), &frame) != nil || frame.Version != "2.0" {
			return errors.New("invalid Helper message")
		}
		switch {
		case frame.Method == "helper.heartbeat" && frame.ID > 0:
			deadline = time.Now().Add(heartbeatTimeout)
			if link.android && len(frame.Params) > 0 {
				var state struct {
					DesktopState       string `json:"desktop_state"`
					AccessibilityReady *bool  `json:"accessibility_ready"`
				}
				if json.Unmarshal(frame.Params, &state) == nil {
					if state.AccessibilityReady != nil {
						p.reportAndroidAccessibility(link, *state.AccessibilityReady)
					}
					switch state.DesktopState {
					case "screen_off", "locked", "unlocked":
						p.reportAndroidDesktop(link, state.DesktopState)
					}
				}
			}
			if err := link.send(frame.ID, "", nil, true); err != nil {
				return err
			}
		case frame.Method == "audio.state_changed" && frame.ID == 0:
			var event proto.AudioState
			if json.Unmarshal(frame.Params, &event) == nil {
				p.mu.Lock()
				events := p.audioEvents
				p.mu.Unlock()
				if events != nil {
					select {
					case events <- helperAudioEvent{link, event}:
					case <-ctx.Done():
						return ctx.Err()
					default:
						return errors.New("audio state event queue full")
					}
				}
			}
		case frame.Method == "task.control" && frame.ID == 0:
			var control overlayControl
			if json.Unmarshal(frame.Params, &control) != nil || !proto.TaskIDPattern.MatchString(control.TaskID) ||
				(control.Action != "pause" && control.Action != "resume" && control.Action != "cancel") {
				return errors.New("invalid Helper task control")
			}
			select {
			case p.controls <- control:
			case <-ctx.Done():
				return ctx.Err()
			}
		case frame.Method == "" && frame.ID > 0:
			var reply captureReply
			if json.Unmarshal(frame.Result, &reply) != nil {
				return errors.New("invalid Helper capture response")
			}
			link.mu.Lock()
			if pending := link.waiting[frame.ID]; pending != nil {
				select {
				case pending <- reply:
				default:
				}
			}
			link.mu.Unlock()
		default:
			return errors.New("unexpected Helper message")
		}
	}
}
