//go:build linux

package main

import (
	"os"
	"strconv"

	"golang.org/x/sys/unix"
)

func newPowerQoS() func(bool) {
	priority, err := unix.Getpriority(unix.PRIO_PROCESS, os.Getpid())
	if err != nil {
		return nil
	}
	// Linux returns 20 minus the actual nice value.
	priority = 20 - priority
	var caps [2]unix.CapUserData
	header := unix.CapUserHeader{Version: unix.LINUX_CAPABILITY_VERSION_3}
	privileged := unix.Capget(&header, &caps[0]) == nil && caps[0].Effective&(1<<unix.CAP_SYS_NICE) != 0
	var limit unix.Rlimit
	if !privileged && (unix.Getrlimit(unix.RLIMIT_NICE, &limit) != nil || limit.Cur < uint64(20-priority)) {
		return nil
	}
	target := max(priority, 8)
	saved := make(map[int]int)
	idleApplied := false
	return func(idle bool) {
		if idle == idleApplied {
			return
		}
		tasks, err := os.ReadDir("/proc/self/task")
		if err != nil {
			return
		}
		idleApplied = idle
		for _, entry := range tasks {
			tid, err := strconv.Atoi(entry.Name())
			if err != nil {
				continue
			}
			raw, err := unix.Getpriority(unix.PRIO_PROCESS, tid)
			if err != nil {
				continue
			}
			nice := 20 - raw
			if idle && nice < target {
				if !privileged && uint64(20-nice) > limit.Cur {
					continue
				}
				if unix.Setpriority(unix.PRIO_PROCESS, tid, target) == nil {
					saved[tid] = nice
				}
			} else if !idle && nice == target {
				prior, ok := saved[tid]
				if !ok {
					// Threads spawned during idle can inherit the lower priority.
					prior = priority
				}
				_ = unix.Setpriority(unix.PRIO_PROCESS, tid, prior)
			}
		}
		if !idle {
			clear(saved)
		}
	}
}
