package main

import (
	"context"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"syscall"
	"time"
)

func runShellCleanupTest(ctx context.Context, exe string, args []string) (bool, error) {
	result := runLinuxProcess(ctx, 3*time.Second, exe, args, "")
	return result.timedOut, result.launchErr
}

func shellTestProcessRunning(pid int) bool {
	data, err := os.ReadFile("/proc/" + strconv.Itoa(pid) + "/stat")
	if err != nil {
		return false
	}
	stat := string(data)
	end := strings.LastIndexByte(stat, ')')
	return end >= 0 && end+2 < len(stat) && stat[end+2] != 'Z'
}

func configureShellTestChild(child *exec.Cmd) {
	child.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
}
