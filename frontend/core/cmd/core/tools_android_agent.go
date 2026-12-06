//go:build android || (linux && android_agent)

package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"time"

	"ghosthand/proto"
)

var androidComponentName = regexp.MustCompile("^([A-Za-z][A-Za-z0-9_]*[.])+[A-Za-z][A-Za-z0-9_]*/[.A-Za-z][.A-Za-z0-9_$]*$")
var androidHardwareKeys = map[string]string{
	"enter": "KEYCODE_ENTER", "tab": "KEYCODE_TAB", "backspace": "KEYCODE_DEL", "volumeup": "KEYCODE_VOLUME_UP",
	"volumedown": "KEYCODE_VOLUME_DOWN", "power": "KEYCODE_POWER",
}

func (a *agent) executePlatformTool(ctx context.Context, call proto.MCPCall, args proto.GUIArgs, wake <-chan struct{}) (bool, proto.MCPResult) {
	result := proto.MCPResult{TaskID: call.TaskID, CallID: call.CallID}
	if !proto.AndroidToolNames[call.Tool] {
		result.Error = string(proto.ErrCapUnsupported)
		return true, result
	}
	var err error
	switch call.Tool {
	case proto.ToolStatus:
		stats := a.runtimeStatus()
		result.Data, err = json.Marshal(androidPlatformInfo(ctx, a.platform, args, &stats))
	case proto.ToolObserve:
		var jpeg []byte
		capture, cancel := context.WithTimeout(ctx, 12*time.Second)
		jpeg, result.Data, err = a.platform.captureAndroid(capture, call.TaskID, args, 1440, false)
		cancel()
		if err == nil {
			display := call.Display
			display.StepName = "上传观察截图"
			if args.Annotate {
				display.StepName = "上传标注截图"
			}
			a.platform.overlay(taskOverlay{TaskDisplay: display, Visible: true})
			upload, cancel := context.WithTimeout(ctx, 55*time.Second)
			defer cancel()
			var attachment proto.ScreenshotResult
			attachment, err = a.uploadScreenshot(upload, call.TaskID, call.CallID, jpeg, wake)
			result.AttachmentID = attachment.AttachmentID
		}
	case proto.ToolClick, proto.ToolScroll:
		if link := a.platform.helperLink(); link != nil && link.supportsMCP() {
			return false, result
		}
		refreshPlatformState(ctx, a.platform)
		if a.platform.snapshot().DesktopState != "unlocked" {
			return true, proto.MCPResult{TaskID: call.TaskID, CallID: call.CallID, Error: "E_DESKTOP_LOCKED"}
		}
		result.Data, err = androidGestureFallback(ctx, call, args)
	case proto.ToolLaunch, proto.ToolKey, proto.ToolInput:
		if call.Tool != proto.ToolInput {
			refreshPlatformState(ctx, a.platform)
		}
		if a.platform.snapshot().DesktopState != "unlocked" {
			err = errors.New("E_DESKTOP_LOCKED")
			break
		}
		switch call.Tool {
		case proto.ToolLaunch:
			result.Data, err = a.launchAndroidApp(ctx, call, args)
		case proto.ToolKey:
			result.Data, err = a.pressAndroidKeys(ctx, call, args)
		case proto.ToolInput:
			var reply captureReply
			timeout, cancel := context.WithTimeout(ctx, 20*time.Second)
			reply, err = a.platform.callHelper(timeout, call.TaskID, "mcp.call", call)
			cancel()
			if err == nil {
				result.Data = reply.Data
				var state struct {
					NeedsEnter bool `json:"needs_enter"`
				}
				if json.Unmarshal(reply.Data, &state) == nil && state.NeedsEnter {
					_, err = androidCommand(ctx, "input", "keyevent", "KEYCODE_ENTER")
					if err == nil {
						result.Data = json.RawMessage(`{"status":"ok","submitted":true}`)
					}
				}
			}
		}
	case proto.ToolPowerScreen:
		result.Data, _, err = corePowerScreen(ctx, args)
		if err == nil {
			var state proto.DeviceState
			if json.Unmarshal(result.Data, &state) == nil {
				a.platform.set(state.DesktopState, "")
			}
		}
	default:
		return false, result
	}
	if err != nil {
		result.Error = err.Error()
	}
	return true, result
}

func androidGestureFallback(ctx context.Context, call proto.MCPCall, args proto.GUIArgs) (json.RawMessage, error) {
	var argv []string
	switch {
	case call.Tool == proto.ToolClick && args.ElementID == nil && args.X != nil && args.Y != nil &&
		*args.X >= 0 && *args.Y >= 0 && !args.Double && !args.HoverOnly && len(args.Modifiers) == 0:
		x, y := strconv.Itoa(*args.X), strconv.Itoa(*args.Y)
		if args.Button == "right" {
			argv = []string{"swipe", x, y, x, y, "550"}
		}
		if args.Button == "" || args.Button == "left" {
			argv = []string{"tap", x, y}
		}
	case call.Tool == proto.ToolScroll && len(args.FromXY) == 2 && len(args.ToXY) == 2 &&
		args.FromXY[0] >= 0 && args.FromXY[1] >= 0 && args.ToXY[0] >= 0 && args.ToXY[1] >= 0:
		argv = []string{"swipe", strconv.Itoa(args.FromXY[0]), strconv.Itoa(args.FromXY[1]),
			strconv.Itoa(args.ToXY[0]), strconv.Itoa(args.ToXY[1]), "300"}
	}
	if len(argv) == 0 || call.Window != "" || !androidHelperEnabled(ctx) {
		return nil, errors.New("E_HELPER_UNAVAILABLE")
	}
	if !call.Approved {
		return nil, errors.New("E_CONFIRM_REQUIRED")
	}
	if _, err := androidCommand(ctx, "input", argv...); err != nil {
		return nil, err
	}
	return json.RawMessage(`{"status":"ok"}`), nil
}

func (a *agent) launchAndroidApp(ctx context.Context, call proto.MCPCall, args proto.GUIArgs) (json.RawMessage, error) {
	var command []string
	name := strings.TrimSpace(args.App)
	switch {
	case androidComponentName.MatchString(name):
		command = []string{"-n", name}
	case androidPackageName.MatchString(name):
		command = []string{"-a", "android.intent.action.MAIN", "-c", "android.intent.category.LAUNCHER", "-p", name}
	default:
		if uri, err := url.Parse(name); err == nil && uri.Scheme != "" {
			command = []string{"-a", "android.intent.action.VIEW", "-d", name}
		}
	}
	if command == nil {
		timeout, cancel := context.WithTimeout(ctx, 15*time.Second)
		defer cancel()
		reply, err := a.platform.callHelper(timeout, call.TaskID, "mcp.call", call)
		return reply.Data, err
	}
	if args.LaunchArgs != "" {
		command = append(command, "--es", "ghosthand_args", args.LaunchArgs)
	}
	output, err := androidCommand(ctx, "am", append([]string{"start", "--user", "current", "-W"}, command...)...)
	if err != nil || strings.Contains(output, "Error:") || strings.Contains(output, "Status: timeout") {
		return nil, fmt.Errorf("启动 Android 应用失败: %s", output)
	}
	return json.Marshal(map[string]string{"status": "ok", "target": name, "detail": output})
}

func (a *agent) pressAndroidKeys(ctx context.Context, call proto.MCPCall, args proto.GUIArgs) (json.RawMessage, error) {
	link := a.platform.helperLink()
	if link == nil || !link.supportsMCP() {
		return nil, errors.New("E_HELPER_UNAVAILABLE")
	}
	for _, key := range args.Keys {
		name := strings.ToLower(key)
		if _, ok := androidHardwareKeys[name]; !ok {
			switch name {
			case "back", "escape", "home", "recents", "appswitch", "notifications", "quicksettings":
			default:
				return nil, fmt.Errorf("Android 不支持按键 %q", key)
			}
		}
	}
	for _, key := range args.Keys {
		if native := androidHardwareKeys[strings.ToLower(key)]; native != "" {
			argv := []string{"keyevent"}
			for range max(1, args.Repeat) {
				argv = append(argv, native)
			}
			if _, err := androidCommand(ctx, "input", argv...); err != nil {
				return nil, err
			}
			continue
		}
		call.Arguments, _ = json.Marshal(proto.GUIArgs{Keys: []string{key}, Repeat: args.Repeat})
		timeout, cancel := context.WithTimeout(ctx, 10*time.Second)
		_, err := a.platform.callHelper(timeout, call.TaskID, "mcp.call", call)
		cancel()
		if err != nil {
			return nil, err
		}
	}
	return json.Marshal(map[string]string{"status": "ok", "key_count": strconv.Itoa(len(args.Keys))})
}
