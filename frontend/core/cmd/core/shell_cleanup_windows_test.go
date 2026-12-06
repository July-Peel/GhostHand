package main

import (
	"context"
	"os/exec"
	"time"

	"golang.org/x/sys/windows"
)

func runShellCleanupTest(ctx context.Context, exe string, args []string) (bool, error) {
	result := runWinProcess(ctx, 3*time.Second, exe, args, "", "", "system")
	return result.timedOut, result.launchErr
}

func shellTestProcessRunning(pid int) bool {
	handle, err := windows.OpenProcess(windows.SYNCHRONIZE, false, uint32(pid))
	if err != nil {
		return false
	}
	defer windows.CloseHandle(handle)
	status, err := windows.WaitForSingleObject(handle, 0)
	return err == nil && status == uint32(windows.WAIT_TIMEOUT)
}

func configureShellTestChild(*exec.Cmd) {}
