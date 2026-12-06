package main

import (
	"unsafe"

	"golang.org/x/sys/windows"
)

func newPowerQoS() func(bool) {
	proc := kernel.NewProc("SetProcessInformation")
	hasEcoQoS := proc.Find() == nil
	handle := windows.CurrentProcess()
	priority, _ := windows.GetPriorityClass(handle)
	return func(idle bool) {
		const processPowerThrottling = 4
		const executionSpeed = 1
		state := struct{ Version, ControlMask, StateMask uint32 }{1, executionSpeed, 0}
		if idle {
			state.StateMask = executionSpeed
		}
		if hasEcoQoS {
			proc.Call(uintptr(handle), processPowerThrottling, uintptr(unsafe.Pointer(&state)), unsafe.Sizeof(state))
		}
		if priority == windows.NORMAL_PRIORITY_CLASS {
			class := priority
			if idle {
				class = windows.BELOW_NORMAL_PRIORITY_CLASS
			}
			_ = windows.SetPriorityClass(handle, class)
		}
	}
}
