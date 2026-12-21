package main

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"math/rand/v2"
	"net/http"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
	"github.com/coder/websocket/wsjson"

	"ghosthand/launcher/state"
	"ghosthand/proto"
	"ghosthand/proto/sshrunner"
)

type sshOutbound struct {
	kind    proto.MessageType
	payload any
}

type agent struct {
	audio                   *audioRuntime
	power                   *powerGovernor
	cfg                     atomic.Pointer[configuration]
	client                  *http.Client
	local                   *journal
	logs                    *memLogBuffer
	platform                *host
	browser                 *browserBridge
	ssh                     *sshrunner.Manager
	sshEvents               chan sshOutbound
	corePath                string
	coreSHA256              string
	helperPath              string
	operations              chan struct{}
	taskChanges             chan struct{}
	background              chan struct{}
	canUninstall            bool
	welcomed                chan struct{}
	firstWelcome            sync.Once
	rdpMu                   sync.Mutex
	androidHeartbeatCeiling int
	androidHeartbeatLast    int
}

func (a *agent) enqueueSSHOutbound(kind proto.MessageType, payload any) {
	if a.sshEvents == nil {
		return
	}
	select {
	case a.sshEvents <- sshOutbound{kind: kind, payload: payload}:
	default:
		slog.Warn("dropping ssh outbound message due to full queue", "kind", kind)
	}
}

var (
	errReconnect = errors.New("network or power changed")
	errSleeping  = errors.New("system is suspending")
	errHeartbeat = errors.New("controller did not answer heartbeat")
)

func (a *agent) connect(ctx context.Context) {
	delay := time.Second
	for ctx.Err() == nil {
		if a.platform.sleeping.Load() {
			select {
			case <-ctx.Done():
				return
			case <-a.platform.wake:
				continue
			}
		}
		started := time.Now()
		err := a.session(ctx)
		if ctx.Err() != nil {
			return
		}
		if errors.Is(err, errReconnect) || errors.Is(err, errSleeping) {
			a.androidHeartbeatCeiling = 0
			delay = time.Second
			continue
		}
		if a.androidHeartbeatLast > 60 {
			a.androidHeartbeatCeiling = max(60, (a.androidHeartbeatLast-1)/60*60)
			a.androidHeartbeatLast = 0
		}
		if time.Since(started) > 20*time.Second {
			delay = time.Second
		}
		if websocket.CloseStatus(err) == websocket.StatusPolicyViolation || errors.Is(err, errSequence) {
			a.local.resetForFreshSession()
			if enrollErr := a.enroll(ctx); enrollErr != nil {
				slog.Warn("re-enrollment failed", "error", enrollErr)
			}
		}
		slog.Warn("controller disconnected", "error", err, "retry_seconds", delay.Seconds())
		wait := time.Duration(float64(delay) * (0.8 + 0.4*rand.Float64()))
		timer := time.NewTimer(wait)
		select {
		case <-ctx.Done():
		case <-a.platform.wake:
			delay = time.Second
		case <-timer.C:
			delay = min(delay*2, 20*time.Second)
		}
		timer.Stop()
	}
}

func (a *agent) session(ctx context.Context) error {
	cfg := *a.cfg.Load()
	url := strings.Replace(cfg.Server, "http", "ws", 1) + proto.AgentSocketPath
	helloCtx, stopHello := context.WithTimeout(ctx, 8*time.Second)
	defer stopHello()
	conn, response, err := websocket.Dial(helloCtx, url, &websocket.DialOptions{HTTPClient: a.client})
	if err != nil {
		if response != nil && response.Body != nil {
			response.Body.Close()
		}
		return err
	}
	defer conn.CloseNow()
	conn.SetReadLimit(proto.MaxMusicFrame)
	fresh := a.local.isFresh()
	lastAck, running, pendingResults, err := a.local.taskInventory()
	if err != nil {
		return err
	}
	if fresh {
		lastAck = 0
		running = nil
		pendingResults = nil
	}
	snapshot := a.platform.snapshot()
	platform := currentPlatform()
	hello := proto.HelloPayload{
		DeviceID: cfg.DeviceID, Token: cfg.Token, Platform: platform, AgentVersion: version,
		CoreSHA256:         a.coreSHA256,
		DesktopOperations:  platform == proto.Windows,
		TerminalOperations: platform == proto.Windows || platform == proto.Linux || platform == proto.Android,
		LastAck:            lastAck, Fresh: fresh, CapsHash: proto.TaskCapabilitiesHash(platform), RunningTasks: running, State: snapshot,
		TaskInventory: true, PendingTaskResults: pendingResults,
	}
	if a.audio != nil {
		a.audio.syncMu.Lock()
		hello.MusicEngineReady, hello.MusicSourcesHash = true, a.audio.snapshot.AppliedBundleHash
		hello.MusicVerifyReady = true
		hello.MusicVerifyMaxSize = proto.MaxMusicScript
		a.audio.syncMu.Unlock()
		hello.TTSConfigHash = a.audio.tts.Load().ConfigSHA256
	}
	if a.canUninstall {
		if platform == proto.Android {
			hello.CapsHash = proto.AndroidUninstallCapsHash
		} else if platform == proto.Linux {
			hello.CapsHash = proto.LinuxUninstallCapsHash
		} else {
			hello.CapsHash = proto.WindowsUninstallCapsHash
		}
	}
	if a.coreSHA256 != "" {
		if platform == proto.Android {
			hello.CapsHash = proto.AndroidUpdateCapsHash
		} else if platform == proto.Linux {
			hello.CapsHash = proto.LinuxUpdateCapsHash
		} else {
			hello.CapsHash = proto.WindowsUpdateCapsHash
		}
	}
	if err := write(helloCtx, conn, proto.Hello, hello, 0); err != nil {
		return err
	}
	a.platform.reportedPower(snapshot)
	var frame proto.Envelope
	if err := wsjson.Read(helloCtx, conn, &frame); err != nil {
		return err
	}
	var welcome proto.WelcomePayload
	if frame.Version != proto.Version || frame.Type != proto.Welcome || frame.Seq != 0 ||
		json.Unmarshal(frame.Payload, &welcome) != nil || welcome.HeartbeatSec < 15 || welcome.HeartbeatSec > 270 {
		return errors.New("invalid controller welcome")
	}
	if a.audio != nil && welcome.ServerTime > 0 {
		a.audio.clock.Store((welcome.ServerTime - time.Now().UnixMilli()) * int64(time.Millisecond))
	}
	if err := a.local.acceptWelcome(welcome.LastAck); err != nil {
		return err
	}
	policy := proto.DesktopPolicy{}
	if welcome.DesktopPolicy != nil {
		policy = *welcome.DesktopPolicy
	}
	a.platform.applyDesktopPolicy(policy)
	if welcome.TokenRotate != "" {
		if _, err := proto.TokenHash(welcome.TokenRotate); err != nil {
			return err
		}
		cfg.Token = welcome.TokenRotate
		a.cfg.Store(&cfg)
	}
	if welcome.CoreUpdateID != "" {
		if err := a.confirmCoreUpdate(welcome.CoreUpdateID); err != nil {
			return err
		}
	}
	platformStatus(a.platform.snapshot(), true)
	defer func() { platformStatus(a.platform.snapshot(), false) }()
	a.firstWelcome.Do(func() { close(a.welcomed) })
	slog.Info("controller connected", "generation", welcome.ConnGen, "version", version)
	helperReady := snapshot.HelperState == "ready"
	if welcome.NeedCaps || platform == proto.Android {
		if err := a.local.enqueueCaps(capabilitiesReport(platform, hello.CapsHash, helperReady)); err != nil {
			return err
		}
	}
	return a.exchange(ctx, conn, time.Duration(welcome.HeartbeatSec)*time.Second, lastAck, welcome.LastAck, welcome.TaskHeartbeat, welcome.ActiveTaskHeartbeat, welcome.HeartbeatMaxSec, hello.CapsHash, helperReady)
}

func capabilitiesReport(platform proto.Platform, hash string, helperReady bool) proto.CapabilitiesReport {
	report := proto.CapabilitiesReport{Hash: hash, CapsReportPayload: proto.CapsReportPayload{
		Capabilities: proto.TaskCapabilities(platform), FlowsCached: []string{},
	}}
	if platform == proto.Windows {
		report.Tools = proto.DeviceTools
		report.Resources = proto.DeviceResources
	} else if platform == proto.Android {
		if helperReady {
			report.Tools = proto.AndroidTools
			report.Resources = proto.AndroidResources
		} else {
			report.Tools = proto.AndroidRootTools
			report.Resources = proto.AndroidRootResources
		}
	} else if platform == proto.Linux {
		report.Tools = proto.LinuxTools
		report.Resources = proto.LinuxResources
	}
	return report
}

func write(ctx context.Context, conn *websocket.Conn, kind proto.MessageType, payload any, ack uint64) error {
	frame, err := proto.NewEnvelope(kind, payload)
	if err != nil {
		return err
	}
	frame.Ack = ack
	return writeEnvelope(ctx, conn, frame)
}

func writeEnvelope(ctx context.Context, conn *websocket.Conn, frame proto.Envelope) error {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	return wsjson.Write(ctx, conn, frame)
}

type readResult struct {
	frame proto.Envelope
	err   error
}

func (a *agent) exchange(ctx context.Context, conn *websocket.Conn, interval time.Duration, inbound, sent uint64, taskHeartbeat, activeTaskHeartbeat bool, maxHeartbeatSec int, capsHash string, helperReady bool) error {
	ctx, cancel := context.WithCancel(ctx)
	terminals := newTerminalManager(ctx, a.ssh, a.power)
	terminalWriterDone := make(chan struct{})
	go func() {
		defer close(terminalWriterDone)
		for {
			select {
			case <-ctx.Done():
				return
			case event := <-terminals.events:
				if write(ctx, conn, event.kind, event.frame, 0) != nil {
					_ = conn.CloseNow()
					return
				}
			}
		}
	}()
	defer func() {
		cancel()
		terminals.closeAll()
		<-terminalWriterDone
	}()
	if a.ssh != nil {
		defer a.ssh.DisconnectManual()
		go a.ssh.EmitStates()
	}
	bundles := make(chan proto.MusicSourceSyncPayload, 1)
	musicVerify := make(chan struct{}, 1)
	if a.audio != nil {
		musicDone := make(chan struct{})
		defer func() { cancel(); <-musicDone }()
		go func() {
			defer close(musicDone)
			for {
				select {
				case <-ctx.Done():
					return
				case bundle := <-bundles:
					result := a.syncMusic(ctx, bundle)
					if ctx.Err() == nil && write(ctx, conn, proto.MusicSourceSyncResult, result, 0) != nil {
						_ = conn.CloseNow()
						return
					}
				}
			}
		}()
	}
	received := make(chan readResult, 1)
	go func() {
		for {
			var frame proto.Envelope
			err := wsjson.Read(ctx, conn, &frame)
			if err == nil && frame.Seq == 0 && isTerminalCommand(frame.Type) {
				err = terminals.receive(frame)
				if err == nil {
					continue
				}
			}
			select {
			case received <- readResult{frame, err}:
			case <-ctx.Done():
				return
			}
			if err != nil {
				return
			}
		}
	}()
	ticker := newHeartbeatTimer(interval)
	defer ticker.Stop()
	android := currentPlatform() == proto.Android
	maxHeartbeatSec = max(int(interval/time.Second), min(240, maxHeartbeatSec))
	if a.androidHeartbeatCeiling > 0 {
		maxHeartbeatSec = min(maxHeartbeatSec, a.androidHeartbeatCeiling)
	}
	stable := 0
	periodicPing := false
	var releasePing func()
	releaseWake := func() {
		if releasePing != nil {
			releasePing()
			releasePing = nil
		}
	}
	defer releaseWake()
	updateInterval := func(snapshot proto.DeviceState) {
		if !android {
			return
		}
		next := 60
		if snapshot.DesktopState == "screen_off" && snapshot.Charging != nil && !*snapshot.Charging {
			next = 120
			if stable >= 6 {
				next = 240
			} else if stable >= 3 {
				next = 180
			}
		} else {
			stable = 0
		}
		next = min(next, maxHeartbeatSec)
		a.androidHeartbeatLast = next
		newInterval := time.Duration(next) * time.Second
		if newInterval != interval {
			interval = newInterval
			ticker.Reset(interval)
		}
	}
	var lastReported proto.DeviceState
	lastAckSent := inbound
	sendState := func(kind proto.MessageType) error {
		snapshot := a.platform.snapshot()
		if android && helperReady != (snapshot.HelperState == "ready") {
			helperReady = snapshot.HelperState == "ready"
			if err := a.local.enqueueCaps(capabilitiesReport(proto.Android, capsHash, helperReady)); err != nil {
				return err
			}
		}
		updateInterval(snapshot)
		if android {
			seconds := int(interval / time.Second)
			snapshot.HeartbeatSec = &seconds
		}
		if err := write(ctx, conn, kind, snapshot, inbound); err != nil {
			return err
		}
		lastReported, lastAckSent = snapshot, inbound
		a.platform.reportedPower(snapshot)
		platformStatus(snapshot, true)
		return nil
	}

	var taskTicker *time.Ticker
	var taskTick <-chan time.Time
	defer func() {
		if taskTicker != nil {
			taskTicker.Stop()
		}
	}()
	deadline := time.NewTimer(10 * time.Second)
	defer deadline.Stop()
	var timeout <-chan time.Time = deadline.C
	desktopResults := make(chan proto.DesktopResult, 8)
	desktopSlots := make(chan struct{}, 8)
	sshCallSlots := make(chan struct{}, 16)
	if err := sendState(proto.Ping); err != nil {
		return err
	}
	for {
		if a.platform.sleeping.Load() {
			if err := sendState(proto.StateSleeping); err != nil {
				return err
			}
			wait := time.NewTimer(750 * time.Millisecond)
			defer wait.Stop()
			for timeout := wait.C; ; {
				select {
				case <-ctx.Done():
					return ctx.Err()
				case <-timeout:
					return errSleeping
				case input := <-received:
					if input.err != nil || input.frame.Type == proto.Pong {
						return errSleeping
					}
				}
			}
		}
		frames, err := a.local.framesAfter(sent)
		if err != nil {
			return err
		}
		for _, frame := range frames {
			frame.Ack = inbound
			if err := writeEnvelope(ctx, conn, frame); err != nil {
				return err
			}
			sent, lastAckSent = frame.Seq, inbound
		}
		if inbound > lastAckSent {
			// Older controllers treat nil battery fields as an explicit reset.
			// Reuse the last state payload instead of sampling or writing it again.
			if err := write(ctx, conn, proto.Ping, lastReported, inbound); err != nil {
				return err
			}
			lastAckSent = inbound
		}
		tasks, err := a.local.tasks()
		if err != nil {
			return err
		}
		tasks = slices.DeleteFunc(tasks, func(task localTask) bool {
			return task.State == proto.Queued || (activeTaskHeartbeat &&
				(task.State == proto.Paused || task.State == proto.WaitingUser || task.Display.State == proto.WaitingUser))
		})
		if taskHeartbeat && len(tasks) > 0 && taskTicker == nil {
			taskTicker = time.NewTicker(10 * time.Second)
			taskTick = taskTicker.C
		} else if len(tasks) == 0 && taskTicker != nil {
			taskTicker.Stop()
			taskTicker, taskTick = nil, nil
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-a.platform.wake:
			return errReconnect
		case <-a.platform.changed:
			if !a.platform.sleeping.Load() {
				if err := sendState(proto.StateUpdate); err != nil {
					return err
				}
			}
		case <-a.local.changed:
		case out := <-a.sshEvents:
			if err := write(ctx, conn, out.kind, out.payload, inbound); err != nil {
				return err
			}
		case result := <-desktopResults:
			kind := proto.RDPResult
			if result.Kind == proto.BrowserExtensionStatusRequest {
				kind = proto.BrowserExtensionStatusResult
			}
			if err := sendState(proto.StateUpdate); err != nil {
				return err
			}
			if err := write(ctx, conn, kind, result, inbound); err != nil {
				return err
			}
		case <-taskTick:
			for _, task := range tasks {
				if err := write(ctx, conn, proto.TaskHeartbeat, proto.TaskStatus{
					TaskID: task.TaskID, State: task.State, StepIndex: task.Step, HeartbeatOnly: true,
				}, inbound); err != nil {
					return err
				}
			}
		case <-timeout:
			return errHeartbeat
		case <-ticker.Chan():
			releaseWake()
			releasePing = heartbeatWakeLock()
			refreshPlatformState(ctx, a.platform)
			periodicPing = true
			if err := sendState(proto.Ping); err != nil {
				return err
			}
			deadline.Reset(10 * time.Second)
			timeout = deadline.C
		case result := <-received:
			if result.err != nil {
				return result.err
			}
			frame := result.frame
			isDesktop := frame.Seq == 0 && (frame.Type == proto.BrowserExtensionStatusRequest ||
				frame.Type == proto.RDPPreflight || frame.Type == proto.RDPUnlock || frame.Type == proto.RDPLock)
			isPolicy := frame.Seq == 0 && frame.Type == proto.ConfigUpdate
			isAudio := frame.Seq == 0 && (frame.Type == proto.MusicSourceSync || frame.Type == proto.TTSConfigSync || frame.Type == proto.MusicSourceVerify)
			isSSH := frame.Seq == 0 && (frame.Type == proto.SSHConnectMessage ||
				frame.Type == proto.SSHDisconnectMessage || frame.Type == proto.SSHCallMessage)
			if frame.Version != proto.Version || !state.IDPattern.MatchString(frame.ID) ||
				(frame.Seq == 0 && frame.Type != proto.Pong && !isDesktop && !isPolicy && !isSSH && !isAudio) ||
				(frame.Seq > 0 && !validTaskFrame(frame) && !validOperation(frame)) {
				return errors.New("invalid controller message")
			}
			inbound, err = a.local.receive(frame)
			if err != nil {
				return err
			}
			if isAudio {
				if a.audio == nil {
					continue
				}
				if frame.Type == proto.MusicSourceVerify {
					var req proto.MusicSourceVerifyPayload
					if json.Unmarshal(frame.Payload, &req) != nil || !state.IDPattern.MatchString(req.ID) || len(req.Script) > proto.MaxMusicScript {
						return errors.New("invalid music validation request")
					}
					select {
					case musicVerify <- struct{}{}:
						go func(ack uint64) {
							reply := func() proto.MusicSourceVerifyReply {
								defer func() { <-musicVerify }()
								defer a.power.AcquireWork("music verification")()
								return verifyMusicSource(ctx, req)
							}()
							if ctx.Err() == nil && write(ctx, conn, proto.MusicSourceVerifyResult, reply, ack) != nil {
								_ = conn.CloseNow()
							}
						}(inbound)
					default:
						reply := proto.MusicSourceVerifyReply{ID: req.ID, Error: "节点正在验证另一条音源"}
						if err := write(ctx, conn, proto.MusicSourceVerifyResult, reply, inbound); err != nil {
							return err
						}
					}
				} else if frame.Type == proto.MusicSourceSync {
					var bundle proto.MusicSourceSyncPayload
					if json.Unmarshal(frame.Payload, &bundle) != nil {
						return errors.New("invalid music bundle")
					}
					select {
					case bundles <- bundle:
					default:
						// Only the newest pending snapshot matters. This loop is the sole writer.
						select {
						case <-bundles:
						default:
						}
						bundles <- bundle
					}
				} else {
					var cfg proto.TTSConfigSyncPayload
					if json.Unmarshal(frame.Payload, &cfg) != nil {
						return errors.New("invalid TTS config")
					}
					result := a.audio.syncTTS(cfg)
					if result.Error == "" {
						go a.refreshSpeechQueue()
					}
					if err := write(ctx, conn, proto.TTSConfigSyncResult, result, inbound); err != nil {
						return err
					}
				}
			} else if isSSH {
				if err := a.handleSSHFrame(ctx, frame, sshCallSlots); err != nil {
					return err
				}
			} else if isPolicy {
				var policy proto.DesktopPolicy
				if json.Unmarshal(frame.Payload, &policy) != nil {
					return errors.New("invalid desktop policy")
				}
				a.platform.applyDesktopPolicy(policy)
			} else if isDesktop {
				var request proto.DesktopRequest
				if json.Unmarshal(frame.Payload, &request) != nil || !state.IDPattern.MatchString(request.OperationID) {
					return errors.New("invalid desktop operation")
				}
				select {
				case desktopSlots <- struct{}{}:
					go func() {
						defer func() { <-desktopSlots }()
						defer a.power.AcquireWork("desktop")()
						progress := func(stage string) {
							select {
							case desktopResults <- proto.DesktopResult{OperationID: request.OperationID, Kind: frame.Type, Stage: stage}:
							default:
							}
						}
						outcome := a.desktopOperation(ctx, frame.Type, request, progress)
						select {
						case desktopResults <- outcome:
						case <-ctx.Done():
						}
					}()
				default:
					select {
					case desktopResults <- proto.DesktopResult{OperationID: request.OperationID, Kind: frame.Type, Code: proto.ErrBusy}:
					default:
					}
				}
			} else if frame.Type == proto.Pong {
				deadline.Stop()
				timeout = nil
				releaseWake()
				if android && periodicPing {
					periodicPing = false
					if snapshot := a.platform.snapshot(); snapshot.DesktopState == "screen_off" && snapshot.Charging != nil && !*snapshot.Charging {
						stable++
					}
					previous := interval
					updateInterval(a.platform.snapshot())
					if interval != previous {
						if err := sendState(proto.StateUpdate); err != nil {
							return err
						}
					}
				}
			} else {
				if isTaskFrame(frame.Type) {
					signal(a.taskChanges)
				} else {
					signal(a.operations)
				}
			}
		}
	}
}

func (a *agent) handleSSHFrame(ctx context.Context, frame proto.Envelope, slots chan struct{}) error {
	if a.ssh == nil {
		return nil
	}
	switch frame.Type {
	case proto.SSHConnectMessage:
		var payload proto.SSHConnectPayload
		if json.Unmarshal(frame.Payload, &payload) != nil || !state.IDPattern.MatchString(payload.SSHDeviceID) {
			return errors.New("invalid ssh.connect payload")
		}
		a.ssh.Connect(payload)
	case proto.SSHDisconnectMessage:
		var payload proto.SSHDisconnectPayload
		if json.Unmarshal(frame.Payload, &payload) != nil || !state.IDPattern.MatchString(payload.SSHDeviceID) {
			return errors.New("invalid ssh.disconnect payload")
		}
		a.ssh.DisconnectGeneration(payload.SSHDeviceID, payload.Generation)
	case proto.SSHCallMessage:
		var payload proto.SSHMCPCallPayload
		if json.Unmarshal(frame.Payload, &payload) != nil || !state.IDPattern.MatchString(payload.CallID) ||
			!state.IDPattern.MatchString(payload.TargetDeviceID) {
			return errors.New("invalid ssh.mcp_call payload")
		}
		select {
		case slots <- struct{}{}:
			go func() {
				defer func() { <-slots }()
				defer a.power.AcquireWork("ssh tool")()
				res := a.ssh.ExecuteTool(ctx, payload.TargetDeviceID, payload.Generation, proto.MCPCall{
					CallID:    payload.CallID,
					TaskID:    payload.TaskID,
					Tool:      payload.Tool,
					Arguments: payload.Arguments,
					Approved:  payload.Approved,
				})
				a.enqueueSSHOutbound(proto.SSHResultMessage, proto.SSHMCPResultPayload{
					CallID:         payload.CallID,
					TargetDeviceID: payload.TargetDeviceID,
					TaskID:         payload.TaskID,
					Generation:     payload.Generation,
					Data:           res.Data,
					Error:          res.Error,
				})
			}()
		default:
			a.enqueueSSHOutbound(proto.SSHResultMessage, proto.SSHMCPResultPayload{
				CallID:         payload.CallID,
				TargetDeviceID: payload.TargetDeviceID,
				TaskID:         payload.TaskID,
				Generation:     payload.Generation,
				Error:          string(proto.ErrBusy),
			})
		}
	}
	return nil
}

func (a *agent) occupyBackground(ctx context.Context) (func(), error) {
	select {
	case a.background <- struct{}{}:
		return func() { <-a.background }, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func validOperation(frame proto.Envelope) bool {
	var op proto.Operation
	if json.Unmarshal(frame.Payload, &op) != nil || !state.IDPattern.MatchString(op.ID) {
		return false
	}
	switch frame.Type {
	case proto.AgentUpdate, proto.AndroidAPKUpdate:
		return op.Release != nil && state.IDPattern.MatchString(op.Release.ID)
	case proto.LogCollect:
		return op.Hours >= 1 && op.Hours <= 168
	case proto.AgentRestart, proto.HelperRestart, proto.AgentRollback, proto.DeviceReboot, proto.DeviceWake, proto.DeviceScreenOff:
		return true
	case proto.AgentUninstall:
		return op.Hours == 0 && op.Release == nil
	default:
		return false
	}
}
