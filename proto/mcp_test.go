package proto

import (
	"encoding/json"
	"strings"
	"testing"
)

func TestDeviceToolsCountAndValidation(t *testing.T) {
	if len(DeviceTools) != 33 {
		t.Fatalf("DeviceTools count = %d, want 33", len(DeviceTools))
	}
	if len(DeviceResources) != 6 {
		t.Fatalf("DeviceResources count = %d, want 6", len(DeviceResources))
	}

	cases := []struct {
		name    string
		tool    string
		args    string
		wantErr bool
	}{
		{name: "shell.exec valid", tool: ToolShellExec, args: `{"command":"Get-Process | Select-Object -First 5","shell":"powershell","run_as":"system","timeout_sec":120}`},
		{name: "shell.exec invalid run_as", tool: ToolShellExec, args: `{"command":"dir","run_as":"guest"}`, wantErr: true},
		{name: "script.run valid", tool: ToolScriptRun, args: `{"content":"Write-Output 'ok'","interpreter":"powershell","args":["-v"],"keep_file":false}`},
		{name: "script.run empty", tool: ToolScriptRun, args: `{}`, wantErr: true},
		{name: "terminal.open valid", tool: ToolTerminalOpen, args: `{"shell":"wt","command":"ping 127.0.0.1 -n 3","title":"Ping"}`},
		{name: "process.manage kill", tool: ToolProcessManage, args: `{"action":"kill_tree","pid":1234}`},
		{name: "process.manage service", tool: ToolProcessManage, args: `{"action":"service_status","name":"Spooler"}`},
		{name: "process.manage missing target", tool: ToolProcessManage, args: `{"action":"kill"}`, wantErr: true},
		{name: "fs.list valid", tool: ToolFSList, args: `{"path":"C:\\Windows\\System32","pattern":"*.exe","limit":50}`},
		{name: "fs.read valid", tool: ToolFSRead, args: `{"path":"%USERPROFILE%\\Desktop\\sysinfo.ps1","offset_line":1,"max_lines":200}`},
		{name: "fs.write valid", tool: ToolFSWrite, args: `{"path":"C:\\Temp\\test.txt","content":"hello","mode":"overwrite"}`},
		{name: "clipboard.manage set", tool: ToolClipboard, args: `{"action":"set","text":"hello world"}`},
		{name: "clipboard.manage set missing text", tool: ToolClipboard, args: `{"action":"set"}`, wantErr: true},
		{name: "power_screen valid", tool: ToolPowerScreen, args: `{"action":"keep_awake","duration_sec":600}`},
		{name: "app.launch path and args", tool: ToolLaunch, args: `{"name_or_path":"C:\\Windows\\System32\\cmd.exe","args":"/c echo hi","run_as_admin":true}`},
		{name: "ui.click middle with modifiers", tool: ToolClick, args: `{"x":100,"y":200,"button":"middle","modifiers":["Ctrl","Shift"]}`},
		{name: "ui.input_text long paste", tool: ToolInput, args: `{"text":"` + strings.Repeat("a", 5000) + `","mode":"paste","submit":true}`},
		{name: "ui.press_key repeat", tool: ToolKey, args: `{"keys":["Win","R"],"repeat":1}`},
		{name: "window.control by title", tool: ToolWindowControl, args: `{"title_contains":"任务管理器","action":"focus"}`},
		{name: "music.search valid", tool: ToolMusicSearch, args: `{"keyword":"周杰伦 晴天","platform":"wy","page":1,"limit":10}`},
		{name: "music.search blank keyword", tool: ToolMusicSearch, args: `{"keyword":"   "}`, wantErr: true},
		{name: "music.download by track_id", tool: ToolMusicDownload, args: `{"track_id":"trk_wy_186016","quality":"flac","include_lyric":true}`},
		{name: "music.download missing selector", tool: ToolMusicDownload, args: `{"quality":"320k"}`, wantErr: true},
		{name: "music.download traversal filename", tool: ToolMusicDownload, args: `{"keyword":"晴天","filename":"../evil.mp3"}`, wantErr: true},
		{name: "music.download reserved filename", tool: ToolMusicDownload, args: `{"keyword":"晴天","filename":"CON.mp3"}`, wantErr: true},
		{name: "music.download control char filename", tool: ToolMusicDownload, args: `{"keyword":"晴天","filename":"song\u0000.mp3"}`, wantErr: true},
		{name: "music.play by keyword", tool: ToolMusicPlay, args: `{"keyword":"周杰伦 晴天","quality":"hires","volume_pct":80,"marquee_mode":"flash_then_banner"}`},
		{name: "music.play blank path", tool: ToolMusicPlay, args: `{"path":"   "}`, wantErr: true},
		{name: "music.control seek valid", tool: ToolMusicControl, args: `{"action":"seek","position_ms":12000}`},
		{name: "music.control seek missing position", tool: ToolMusicControl, args: `{"action":"seek"}`, wantErr: true},
		{name: "tts.speak valid text", tool: ToolTTSSpeak, args: `{"text":"君不见，黄河之水天上来","voice":"云健","style_preset":"poetry","music_policy":"duck"}`},
		{name: "tts.speak 50k chinese chars", tool: ToolTTSSpeak, args: `{"text":"` + strings.Repeat("诗", 50000) + `"}`},
		{name: "tts.speak conflict text and file_path", tool: ToolTTSSpeak, args: `{"text":"hello","file_path":"/tmp/a.md"}`, wantErr: true},
		{name: "tts.speak empty", tool: ToolTTSSpeak, args: `{}`, wantErr: true},
		{name: "tts.control volume valid", tool: ToolTTSControl, args: `{"action":"volume","volume_pct":75}`},
		{name: "tts.control volume missing pct", tool: ToolTTSControl, args: `{"action":"volume"}`, wantErr: true},
		{name: "tts.voices default", tool: ToolTTSVoices, args: `{}`},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := ValidateTool(tc.tool, json.RawMessage(tc.args))
			if (err != nil) != tc.wantErr {
				t.Fatalf("ValidateTool(%s) err = %v, wantErr = %v", tc.tool, err, tc.wantErr)
			}
		})
	}
}
