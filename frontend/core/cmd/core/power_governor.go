package main

import (
	"log/slog"
	"os"
	"runtime"
	"runtime/debug"
	"sync"
	"time"

	"ghosthand/proto"
	"ghosthand/proto/edgetts"
	"ghosthand/proto/musicsource"
)

type powerGovernor struct {
	mu          sync.Mutex
	work        int
	state       string
	timer       *time.Timer
	closed      bool
	cooldown    time.Duration
	burst       int
	manageGC    bool
	manageProcs bool
	qos         func(bool)
	onIdle      func()
}

func newPowerGovernor(platform proto.Platform) *powerGovernor {
	memory, burst := int64(160<<20), min(4, runtime.NumCPU())
	if platform == proto.Android {
		memory, burst = 80<<20, min(2, runtime.NumCPU())
	}
	if os.Getenv("GOMEMLIMIT") == "" {
		debug.SetMemoryLimit(memory)
	}
	g := &powerGovernor{
		state: "idle", cooldown: 20 * time.Second, burst: burst,
		manageGC: os.Getenv("GOGC") == "", manageProcs: os.Getenv("GOMAXPROCS") == "",
		qos: newPowerQoS(),
	}
	g.tune(true)
	return g
}

func (g *powerGovernor) tune(idle bool) {
	procs, gc := g.burst, 100
	if idle {
		procs, gc = 1, 65
	}
	if g.manageProcs {
		runtime.GOMAXPROCS(procs)
	}
	if g.manageGC {
		debug.SetGCPercent(gc)
	}
	if g.qos != nil {
		g.qos(idle)
	}
}

func (g *powerGovernor) AcquireWork(tag string) func() {
	if g == nil {
		return func() {}
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.closed {
		return func() {}
	}
	g.work++
	if g.work == 1 {
		if g.timer != nil {
			g.timer.Stop()
			g.timer = nil
		}
		g.state = "active"
		g.tune(false)
		slog.Debug("resource governor active", "work", tag)
	}
	return sync.OnceFunc(g.releaseWork)
}

func (g *powerGovernor) releaseWork() {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.work--
	if g.closed || g.work != 0 {
		return
	}
	g.state = "cooldown"
	slog.Debug("resource governor cooldown")
	var timer *time.Timer
	timer = time.AfterFunc(g.cooldown, func() {
		g.mu.Lock()
		if g.timer != timer || g.work != 0 || g.closed {
			g.mu.Unlock()
			return
		}
		g.timer = nil
		g.state = "idle"
		if g.onIdle != nil {
			g.onIdle()
		}
		g.tune(true)
		g.mu.Unlock()
		g.reclaimMemory()
		slog.Debug("resource governor cooldown finished", "governor_state", g.currentState())
	})
	g.timer = timer
}

func (g *powerGovernor) reclaimMemory() {
	if g == nil {
		return
	}
	g.mu.Lock()
	idle := !g.closed && g.state == "idle"
	g.mu.Unlock()
	if idle {
		// FreeOSMemory performs a garbage collection before returning pages.
		debug.FreeOSMemory()
	}
}

func (g *powerGovernor) currentState() string {
	if g == nil {
		return "idle"
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.state
}

func (g *powerGovernor) close() {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.closed = true
	if g.timer != nil {
		g.timer.Stop()
		g.timer = nil
	}
	if g.qos != nil {
		g.qos(false)
	}
}

func (a *agent) releaseIdleResources() {
	a.client.CloseIdleConnections()
	musicsource.CloseIdleConnections()
	edgetts.CloseIdleConnections()
	a.local.pruneResults()
	if a.audio != nil {
		a.audio.pruneIdle()
	}
}

type coreRuntimeStatus struct {
	State       string  `json:"governor_state"`
	Goroutines  int     `json:"goroutines"`
	HeapAllocMB float64 `json:"heap_alloc_mb"`
	HeapInuseMB float64 `json:"heap_inuse_mb"`
	MusicVMs    int     `json:"music_vms_loaded"`
}

func (a *agent) runtimeStatus() coreRuntimeStatus {
	var mem runtime.MemStats
	runtime.ReadMemStats(&mem)
	stats := coreRuntimeStatus{
		State: a.power.currentState(), Goroutines: runtime.NumGoroutine(),
		HeapAllocMB: float64(mem.HeapAlloc) / (1 << 20), HeapInuseMB: float64(mem.HeapInuse) / (1 << 20),
	}
	if a.audio != nil {
		stats.MusicVMs = a.audio.manager.Loaded()
	}
	return stats
}
