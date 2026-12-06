package musicsource

import (
	"context"
	"testing"

	"ghosthand/proto"
)

func TestSandboxTimersEndWithCallAndEviction(t *testing.T) {
	ctx := context.Background()
	script := `
		let leaked = 0;
		setInterval(() => { leaked++; }, 10);
		lx.on('request', ({info}) => {
			if (info.start) {
				setInterval(() => { leaked++; }, 10);
				setTimeout(() => { leaked++; }, 5);
				return leaked;
			}
			return new Promise(resolve => setTimeout(() => resolve(leaked), 60));
		});
		lx.send('inited', {sources: {kw: {actions: ['musicUrl'], qualitys: ['128k']}}});
	`
	r, statuses := Build(ctx, []proto.MusicSourceItem{{ID: "source", Name: "source", Script: script}}, "desktop", Network{})
	var m Manager
	m.Swap(r)
	defer m.Evict()
	if len(statuses) != 1 || statuses[0].State != "loaded" {
		t.Fatalf("build statuses = %+v", statuses)
	}
	registry, release := m.Acquire()
	defer release()
	box := registry.entries[0].sandbox
	var count int
	for _, start := range []bool{true, false} {
		err := box.Call(ctx, "kw", "musicUrl", map[string]bool{"start": start}, &count)
		if err != nil || count != 0 {
			t.Fatalf("call(start=%v) count=%d, error=%v", start, count, err)
		}
		if box.jobs != nil || len(box.timers) != 0 {
			t.Fatal("async jobs were retained outside the call")
		}
	}
	m.Evict()
	if m.Loaded() != 0 || box.closed {
		t.Fatal("eviction must retire the registry without closing an active reader")
	}
	release()
	if !box.closed || box.vm != nil {
		t.Fatal("retired sandbox was not released")
	}
}
