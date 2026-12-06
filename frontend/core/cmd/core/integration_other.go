//go:build !android && (!linux || !android_agent)

package main

import (
	"context"
	"os"
	"runtime"
	"time"

	"ghosthand/proto"
)

func currentPlatform() proto.Platform { return proto.Platform(runtime.GOOS) }

func (p *host) capture(ctx context.Context, task string) ([]byte, error) {
	return p.captureWithHelper(ctx, task)
}

func (a *agent) executePlatformTool(context.Context, proto.MCPCall, proto.GUIArgs, <-chan struct{}) (bool, proto.MCPResult) {
	return false, proto.MCPResult{}
}

func configurePlatformTransport() {}

func refreshPlatformState(context.Context, *host) {}

func platformStatus(proto.DeviceState, bool) {}

func platformInfo(_ context.Context, p *host, _ proto.GUIArgs) any {
	return struct {
		proto.DeviceState
		Memory *memoryStatus `json:"memory,omitempty"`
	}{p.snapshot(), deviceMemory()}
}

func platformLogs(context.Context, time.Time) [][]byte { return nil }

func platformSignals() []os.Signal { return nil }

func (a *agent) runPlatformUpdate(context.Context, proto.Operation) error {
	return errUnsupportedOperation
}

func platformOperation(context.Context, proto.MessageType) error { return errUnsupportedOperation }

func newHeartbeatTimer(interval time.Duration) heartbeatTimer {
	return standardHeartbeatTimer{time.NewTicker(interval)}
}

func heartbeatWakeLock() func() { return func() {} }
