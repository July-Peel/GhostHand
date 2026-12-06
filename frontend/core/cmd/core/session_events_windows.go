package main

import (
	"context"
	"log/slog"
	"runtime"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

var (
	sessionUser32          = windows.NewLazySystemDLL("user32.dll")
	sessionDefWindowProc   = sessionUser32.NewProc("DefWindowProcW")
	sessionPostQuitMessage = sessionUser32.NewProc("PostQuitMessage")
)

func (p *host) monitorWindowsSession(ctx context.Context) {
	if ctx.Err() != nil {
		return
	}
	if err := p.runSessionWindow(ctx); err != nil && ctx.Err() == nil {
		slog.Debug("Windows session notifications unavailable", "error", err)
		ticker := time.NewTicker(25 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				signal(p.sessionEvents)
			}
		}
	}
}

func (p *host) runSessionWindow(ctx context.Context) error {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	var instance windows.Handle
	if err := windows.GetModuleHandleEx(windows.GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, nil, &instance); err != nil {
		return err
	}
	name, _ := windows.UTF16PtrFromString("GhostHandCoreSessionEvents")
	const wmClose, wmPowerBroadcast, wmWTSSessionChange = 0x10, 0x218, 0x02B1
	proc := windows.NewCallback(func(hwnd, msg, wParam, lParam uintptr) uintptr {
		switch msg {
		case wmWTSSessionChange:
			signal(p.sessionEvents)
			return 0
		case wmPowerBroadcast:
			switch wParam {
			case 4: // PBT_APMSUSPEND
				p.sleeping.Store(true)
				signal(p.changed)
			case 7, 18: // PBT_APMRESUMESUSPEND, PBT_APMRESUMEAUTOMATIC
				p.sleeping.Store(false)
				p.powerChanged()
				signal(p.wake)
				signal(p.sessionEvents)
			default:
				p.powerChanged()
			}
			return 1
		case wmClose:
			sessionPostQuitMessage.Call(0)
			return 0
		}
		result, _, _ := sessionDefWindowProc.Call(hwnd, msg, wParam, lParam)
		return result
	})
	class := struct {
		size, style                        uint32
		wndProc                            uintptr
		classExtra, windowExtra            int32
		instance, icon, cursor, background uintptr
		menu, name                         *uint16
		smallIcon                          uintptr
	}{wndProc: proc, instance: uintptr(instance), name: name}
	class.size = uint32(unsafe.Sizeof(class))
	if atom, _, err := sessionUser32.NewProc("RegisterClassExW").Call(uintptr(unsafe.Pointer(&class))); atom == 0 {
		return err
	}
	defer sessionUser32.NewProc("UnregisterClassW").Call(uintptr(unsafe.Pointer(name)), uintptr(instance))
	hwnd, _, err := sessionUser32.NewProc("CreateWindowExW").Call(
		0, uintptr(unsafe.Pointer(name)), 0, 0, 0, 0, 0, 0, 0, 0, uintptr(instance), 0)
	if hwnd == 0 {
		return err
	}
	defer sessionUser32.NewProc("DestroyWindow").Call(hwnd)
	if ok, _, err := wts.NewProc("WTSRegisterSessionNotification").Call(hwnd, 0); ok == 0 {
		return err
	}
	defer wts.NewProc("WTSUnRegisterSessionNotification").Call(hwnd)
	post := sessionUser32.NewProc("PostMessageW")
	posted := make(chan struct{})
	stop := context.AfterFunc(ctx, func() {
		defer close(posted)
		post.Call(hwnd, wmClose, 0, 0)
	})
	defer func() {
		if !stop() {
			<-posted
		}
	}()

	signal(p.sessionEvents)
	get := sessionUser32.NewProc("GetMessageW")
	dispatch := sessionUser32.NewProc("DispatchMessageW")
	var msg struct {
		window         uintptr
		message        uint32
		wParam, lParam uintptr
		time           uint32
		x, y           int32
		private        uint32
	}
	for {
		result, _, err := get.Call(uintptr(unsafe.Pointer(&msg)), 0, 0, 0)
		switch int32(result) {
		case -1:
			return err
		case 0:
			return nil
		default:
			dispatch.Call(uintptr(unsafe.Pointer(&msg)))
		}
	}
}
