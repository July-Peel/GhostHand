package main

import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"sync/atomic"
	"time"

	"ghosthand/proto"
)

type heartbeatTimer interface {
	Chan() <-chan time.Time
	Reset(time.Duration)
	Stop()
}

type standardHeartbeatTimer struct{ *time.Ticker }

func (t standardHeartbeatTimer) Chan() <-chan time.Time { return t.C }

type host struct {
	audioEvents        chan helperAudioEvent
	audioDisconnected  func(*helperLink)
	captureMu          sync.Mutex
	androidMaintenance sync.RWMutex
	mu                 sync.Mutex
	desktop            string
	manualMu           sync.Mutex
	manualCancel       func()
	manualTimer        *time.Timer
	manualStopContext  func() bool
	helper             string
	battery            *int
	charging           *bool
	sampledAt          time.Time
	sentPct            *int
	sentAC             *bool
	ipc                *helperLink
	overlayMu          sync.Mutex
	taskOverlay        taskOverlay
	controls           chan overlayControl
	wake               chan struct{}
	changed            chan struct{}
	restart            chan chan error
	sleeping           atomic.Bool
	awakeDesired       atomic.Bool
	awakeChanged       chan struct{}
	sessionEvents      chan struct{}
}

func newHost(desktop, helper string) *host {
	battery, charging := powerStatus()
	return &host{desktop: desktop, helper: helper, battery: battery, charging: charging, sampledAt: time.Now(),
		sentPct: battery, sentAC: charging, controls: make(chan overlayControl, 8),
		wake: make(chan struct{}, 1), changed: make(chan struct{}, 1), restart: make(chan chan error),
		awakeChanged: make(chan struct{}, 1), sessionEvents: make(chan struct{}, 1)}
}

func (p *host) applyDesktopPolicy(policy proto.DesktopPolicy) {
	if p.awakeDesired.Swap(policy.KeepSystemAwake) != policy.KeepSystemAwake {
		signal(p.awakeChanged)
	}
}

func (p *host) runAwakePolicy(ctx context.Context) {
	var release func()
	defer func() {
		if release != nil {
			release()
		}
	}()
	for ctx.Err() == nil {
		select {
		case <-ctx.Done():
			return
		case <-p.awakeChanged:
			if p.awakeDesired.Load() {
				if release == nil {
					release = keepAwake()
				}
			} else if release != nil {
				release()
				release = nil
			}
		}
	}
}

func (p *host) set(desktop, helper string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	changed := false
	if desktop != "" && desktop != p.desktop {
		p.desktop = desktop
		changed = true
	}
	if helper != "" && helper != p.helper {
		p.helper = helper
		changed = true
	}
	if changed {
		signal(p.changed)
	}
}

func (p *host) desktopState() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.desktop
}

func (p *host) reportAndroidDesktop(link *helperLink, state string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.ipc == link && p.desktop != state {
		p.desktop = state
		signal(p.changed)
	}
}

func (p *host) reportAndroidAccessibility(link *helperLink, ready bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.ipc != link || link.accessibility.Swap(ready) == ready {
		return
	}
	p.helper = "unavailable"
	if link.supportsMCP() {
		p.helper = "ready"
	}
	signal(p.changed)
	signal(p.sessionEvents)
}

func (p *host) powerScreen(ctx context.Context, args proto.GUIArgs) ([]byte, bool, error) {
	if currentPlatform() == proto.Windows && args.Action == "keep_awake" {
		if err := ctx.Err(); err != nil {
			return nil, true, err
		}
		duration := args.DurationSec
		if duration <= 0 {
			duration = 300
		}
		duration = min(duration, 86400)
		p.manualKeepAwake(ctx, time.Duration(duration)*time.Second)
		data, err := json.Marshal(map[string]any{"status": "ok", "action": "keep_awake", "duration_sec": duration})
		return data, true, err
	}
	return corePowerScreen(ctx, args)
}

func (p *host) manualKeepAwake(ctx context.Context, duration time.Duration) {
	p.manualMu.Lock()
	defer p.manualMu.Unlock()
	if p.manualTimer != nil {
		p.manualTimer.Stop()
		p.manualStopContext()
	} else {
		p.manualCancel = keepAwake()
	}
	var timer *time.Timer
	clearRequest := func() {
		p.manualMu.Lock()
		defer p.manualMu.Unlock()
		if p.manualTimer == timer {
			p.clearManualKeepAwake()
		}
	}
	timer = time.AfterFunc(duration, clearRequest)
	p.manualTimer = timer
	p.manualStopContext = context.AfterFunc(ctx, clearRequest)
}

func (p *host) stopManualKeepAwake() {
	p.manualMu.Lock()
	defer p.manualMu.Unlock()
	p.clearManualKeepAwake()
}

func (p *host) clearManualKeepAwake() {
	if p.manualTimer != nil {
		p.manualTimer.Stop()
		p.manualStopContext()
		p.manualCancel()
		p.manualTimer, p.manualStopContext, p.manualCancel = nil, nil, nil
	}
}

func (p *host) snapshot() proto.DeviceState {
	p.mu.Lock()
	defer p.mu.Unlock()
	if time.Since(p.sampledAt) >= 10*time.Minute {
		p.readBattery()
	}
	return proto.DeviceState{DesktopState: p.desktop, HelperState: p.helper, BatteryPct: p.battery, Charging: p.charging}
}

func (p *host) reportedPower(snapshot proto.DeviceState) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.sentPct, p.sentAC = snapshot.BatteryPct, snapshot.Charging
	p.notifyPowerChange()
}

func (p *host) readBattery() {
	p.battery, p.charging = powerStatus()
	p.sampledAt = time.Now()
}

func (p *host) powerChanged() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.readBattery()
	p.notifyPowerChange()
}

func (p *host) notifyPowerChange() {
	changed := (p.sentPct == nil) != (p.battery == nil)
	if p.sentPct != nil && p.battery != nil {
		changed = changed || *p.battery-*p.sentPct >= 5 || *p.sentPct-*p.battery >= 5
	}
	if changed || (p.sentAC == nil) != (p.charging == nil) ||
		(p.sentAC != nil && p.charging != nil && *p.sentAC != *p.charging) {
		signal(p.changed)
	}
}

func (p *host) restartHelper(ctx context.Context) error {
	reply := make(chan error, 1)
	select {
	case p.restart <- reply:
	case <-ctx.Done():
		return errors.New("helper supervisor is unavailable")
	}
	select {
	case err := <-reply:
		return err
	case <-ctx.Done():
		return errors.New("helper restart did not finish")
	}
}
