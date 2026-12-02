//go:build android || (linux && android_agent)

package main

import (
	"fmt"
	"log/slog"
	"os"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
)

type androidHeartbeatTimer struct {
	file     *os.File
	ticks    chan time.Time
	done     chan struct{}
	fallback bool
	period   atomic.Int64
}

func newHeartbeatTimer(interval time.Duration) heartbeatTimer {
	fd, err := unix.TimerfdCreate(unix.CLOCK_BOOTTIME_ALARM, unix.TFD_CLOEXEC|unix.TFD_NONBLOCK)
	fallback := err != nil
	if fallback {
		slog.Warn("Android wake alarm unavailable", "error", err)
		fd, err = unix.TimerfdCreate(unix.CLOCK_BOOTTIME, unix.TFD_CLOEXEC|unix.TFD_NONBLOCK)
	}
	if err == nil {
		timer := &androidHeartbeatTimer{file: os.NewFile(uintptr(fd), "android-heartbeat"), ticks: make(chan time.Time, 1), done: make(chan struct{}), fallback: fallback}
		if err = timer.set(interval); err == nil {
			if timer.fallback {
				timer.holdFallback()
			}
			go timer.run()
			return timer
		}
		_ = timer.file.Close()
	}
	slog.Warn("Android heartbeat using the Go timer", "error", err)
	return standardHeartbeatTimer{time.NewTicker(interval)}
}

func (t *androidHeartbeatTimer) run() {
	defer close(t.done)
	var buf [8]byte
	for {
		if _, err := t.file.Read(buf[:]); err != nil {
			return
		}
		if t.fallback {
			t.holdFallback()
		}
		select {
		case t.ticks <- time.Now():
		default:
		}
	}
}

func (t *androidHeartbeatTimer) set(interval time.Duration) error {
	t.period.Store(int64(interval))
	spec := unix.NsecToTimespec(int64(interval))
	raw, err := t.file.SyscallConn()
	if err != nil {
		return err
	}
	var setErr error
	err = raw.Control(func(fd uintptr) {
		setErr = unix.TimerfdSettime(int(fd), 0, &unix.ItimerSpec{Value: spec, Interval: spec}, nil)
	})
	if err != nil {
		return err
	}
	return setErr
}

func (t *androidHeartbeatTimer) Reset(interval time.Duration) {
	if err := t.set(interval); err != nil {
		slog.Warn("reset Android heartbeat", "error", err)
	}
	if t.fallback {
		t.holdFallback()
	}
	select {
	case <-t.ticks:
	default:
	}
}

func (t *androidHeartbeatTimer) Chan() <-chan time.Time { return t.ticks }

func (t *androidHeartbeatTimer) Stop() {
	_ = t.file.Close()
	<-t.done
	if t.fallback {
		releaseAndroidWakeLock("ghosthand_hb_fallback")
	}
}

func (t *androidHeartbeatTimer) holdFallback() {
	_ = acquireAndroidWakeLock("ghosthand_hb_fallback", time.Duration(t.period.Load())+15*time.Second)
}

func acquireAndroidWakeLock(name string, duration time.Duration) error {
	return os.WriteFile("/sys/power/wake_lock", []byte(name+" "+strconv.FormatInt(int64(duration), 10)), 0200)
}

func releaseAndroidWakeLock(name string) {
	_ = os.WriteFile("/sys/power/wake_unlock", []byte(name), 0200)
}

func heartbeatWakeLock() func() {
	if err := acquireAndroidWakeLock("ghosthand_hb", 15*time.Second); err != nil {
		return func() {}
	}
	return func() { releaseAndroidWakeLock("ghosthand_hb") }
}

var androidWakeSequence atomic.Uint64

func keepAwake() func() {
	name := fmt.Sprintf("ghosthand_task_%d", androidWakeSequence.Add(1))
	const duration = 25 * time.Second
	if err := acquireAndroidWakeLock(name, duration); err != nil {
		return func() {}
	}
	done, stopped := make(chan struct{}), make(chan struct{})
	go func() {
		defer close(stopped)
		ticker := time.NewTicker(10 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-done:
				return
			case <-ticker.C:
				_ = acquireAndroidWakeLock(name, duration)
			}
		}
	}()
	return sync.OnceFunc(func() { close(done); <-stopped; releaseAndroidWakeLock(name) })
}
