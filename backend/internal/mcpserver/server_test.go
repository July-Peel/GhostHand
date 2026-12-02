package mcpserver

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	"ghosthand/backend/internal/db"
	"ghosthand/backend/internal/settings"
	"ghosthand/backend/internal/workbench"
	"ghosthand/proto"
)

type sshConnectionStub struct {
	device string
	user   int64
	state  proto.ConnState
}

func (s *sshConnectionStub) IsSSHDevice(_ context.Context, device string) bool {
	return device == "ssh1"
}

func (s *sshConnectionStub) ConnectSSH(_ context.Context, user int64, device string) error {
	s.user, s.device, s.state = user, device, proto.Online
	return nil
}

func (s *sshConnectionStub) DisconnectSSH(_ context.Context, user int64, device string) error {
	s.user, s.device, s.state = user, device, proto.Offline
	return nil
}

func (s *sshConnectionStub) ExecuteSSHTool(context.Context, string, proto.MCPCall) (proto.MCPResult, error) {
	panic("SSH connection management must run on the controller")
}

func TestMCPGatewayExposesAllToolsAndResources(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	store, err := db.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer store.Close()

	cfg, err := settings.New(ctx, store, dir)
	if err != nil {
		t.Fatal(err)
	}
	desk, err := workbench.New(store, cfg, dir, false)
	if err != nil {
		t.Fatal(err)
	}
	ssh := &sshConnectionStub{}
	desk.SetSSHExecutor(ssh)

	toolsJSON, _ := json.Marshal(proto.DeviceTools)
	resJSON, _ := json.Marshal(proto.DeviceResources)
	err = store.Write(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `INSERT INTO users(id,username,password_hash,created_at) VALUES (1,'admin','hash',1)`); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO devices
			(id,name,platform,arch,os_version,group_name,conn_state,helper_state,desktop_state,last_seen_at,task_protocol,mcp_tools,mcp_resources)
			VALUES ('win1','WinNode','windows','amd64','Windows 11','default','online','ready','unlocked',1,2,?,?)`,
			string(toolsJSON), string(resJSON)); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO device_credentials(device_id,token_hash,rotated_at) VALUES ('win1','hash',1)`); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO devices
			(id,name,platform,arch,os_version,group_name,conn_state,helper_state,desktop_state,last_seen_at)
			VALUES ('ssh1','SSH Test','linux','amd64','Linux','default','offline','none','headless',1)`); err != nil {
			return err
		}
		_, err := tx.ExecContext(ctx, `INSERT INTO device_credentials(device_id,token_hash,rotated_at) VALUES ('ssh1','ssh-hash',1)`)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}

	gw := New(desk)
	callMCP := func(path, method string, params map[string]any) map[string]any {
		t.Helper()
		body, _ := json.Marshal(map[string]any{
			"jsonrpc": "2.0",
			"id":      1,
			"method":  method,
			"params":  params,
		})
		req := httptest.NewRequest(http.MethodPost, path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Accept", "application/json, text/event-stream")
		req = WithUser(req, 1)
		rec := httptest.NewRecorder()
		gw.HTTP.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("%s status = %d, body = %s", method, rec.Code, rec.Body.String())
		}
		var out map[string]any
		if err := json.Unmarshal(rec.Body.Bytes(), &out); err != nil {
			t.Fatalf("%s unmarshal failed: %v, body=%s", method, err, rec.Body.String())
		}
		return out
	}

	toolsResp := callMCP("/api/mcp?device=win1", "tools/list", nil)
	toolsList := toolsResp["result"].(map[string]any)["tools"].([]any)
	wantTools := len(proto.DeviceTools) + len(workbench.MCPSSHConnectionTools) + 1
	if len(toolsList) != wantTools {
		t.Fatalf("exposed MCP tools = %d, want %d including devices_list and SSH connection tools", len(toolsList), wantTools)
	}

	exposed := make(map[string]bool, len(toolsList))
	for _, value := range toolsList {
		tool := value.(map[string]any)
		name, _ := tool["name"].(string)
		exposed[name] = true
	}
	for _, name := range []string{"music_search", "music_download", "music_play", "music_control", "tts_speak", "tts_control", "tts_voices"} {
		if !exposed[name] {
			t.Errorf("missing audio tool %s", name)
		}
	}

	resResp := callMCP("/api/mcp?device=win1", "resources/list", nil)
	resList := resResp["result"].(map[string]any)["resources"].([]any)
	if len(resList) != len(proto.DeviceResources) {
		t.Fatalf("exposed MCP resources = %d, want %d", len(resList), len(proto.DeviceResources))
	}
	foundAudioRes := false
	for _, value := range resList {
		if uri, _ := value.(map[string]any)["uri"].(string); uri == proto.AudioResource.URI {
			foundAudioRes = true
		}
	}
	if !foundAudioRes {
		t.Fatalf("resources/list missing %s: %v", proto.AudioResource.URI, resList)
	}

	// Spin up a lightweight task responder to test end-to-end audio tool routing & ghosthand://device/audio read.
	workerCtx, stopWorker := context.WithCancel(ctx)
	defer stopWorker()
	var routedCalls []struct {
		Device string
		Tool   string
		Args   string
	}
	workerDone := make(chan struct{})
	go func() {
		defer close(workerDone)
		for workerCtx.Err() == nil {
			changed := store.Changed()
			var id, device, prompt string
			err := store.QueryRowContext(workerCtx, `SELECT id,device_id,prompt FROM tasks WHERE source='mcp' AND state='queued' ORDER BY created_at LIMIT 1`).Scan(&id, &device, &prompt)
			if err == nil {
				var cmd struct {
					Tool string          `json:"tool"`
					Args json.RawMessage `json:"arguments"`
				}
				_ = json.Unmarshal([]byte(prompt), &cmd)
				routedCalls = append(routedCalls, struct {
					Device string
					Tool   string
					Args   string
				}{device, cmd.Tool, string(cmd.Args)})
				var res proto.MCPResult
				switch cmd.Tool {
				case proto.ToolMusicControl:
					res.Data = json.RawMessage(`{"state":"playing","title":"晴天"}`)
				case proto.ToolTTSControl:
					// Leave Data empty to verify server.go's empty-RawMessage fallback to "{}".
				default:
					res.Data = json.RawMessage(`{"status":"ok","tool":"` + cmd.Tool + `"}`)
				}
				resJSON, _ := json.Marshal(res)
				err = store.Write(workerCtx, func(tx *sql.Tx) error {
					if _, err := tx.ExecContext(workerCtx, `INSERT INTO brain_calls(id,task_id,tool,result_json,created_at) VALUES (?,?,?,?,1)`,
						"call_"+id, id, cmd.Tool, string(resJSON)); err != nil {
						return err
					}
					_, err := tx.ExecContext(workerCtx, `UPDATE tasks SET state='succeeded',finished_at=2 WHERE id=?`, id)
					return err
				})
				if err != nil {
					return
				}
				continue
			}
			select {
			case <-workerCtx.Done():
				return
			case <-changed:
			}
		}
	}()

	audioRead := callMCP("/api/mcp?device=win1", "resources/read", map[string]any{"uri": proto.AudioResource.URI})
	contents := audioRead["result"].(map[string]any)["contents"].([]any)
	audioText, _ := contents[0].(map[string]any)["text"].(string)
	var agg map[string]map[string]any
	if err := json.Unmarshal([]byte(audioText), &agg); err != nil {
		t.Fatalf("audio resource JSON invalid: %v (%s)", err, audioText)
	}
	if agg["music"]["title"] != "晴天" || agg["tts"] == nil {
		t.Fatalf("unexpected audio resource aggregation: %+v", agg)
	}

	playResp := callMCP("/api/mcp", "tools/call", map[string]any{
		"name":      "music_play",
		"arguments": map[string]any{"device_id": "WinNode", "keyword": "周杰伦 晴天", "quality": "flac"},
	})
	if res := playResp["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("music_play failed: %+v", res)
	}
	ttsResp := callMCP("/api/mcp?device=win1", "tools/call", map[string]any{
		"name":      "tts_speak",
		"arguments": map[string]any{"text": "君不见黄河之水天上来", "style_preset": "poetry"},
	})
	if res := ttsResp["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("tts_speak failed: %+v", res)
	}
	stopWorker()
	<-workerDone
	if len(routedCalls) != 4 || routedCalls[2].Device != "win1" || routedCalls[2].Tool != proto.ToolMusicPlay || routedCalls[3].Tool != proto.ToolTTSSpeak {
		t.Fatalf("unexpected routed audio calls: %+v", routedCalls)
	}

	callSSH := func(path, tool string, args map[string]string) map[string]any {
		t.Helper()
		response := callMCP(path, "tools/call", map[string]any{"name": tool, "arguments": args})
		result, ok := response["result"].(map[string]any)
		if !ok {
			t.Fatalf("%s response: %v", tool, response)
		}
		return result
	}
	checkConnection := func(result map[string]any, want proto.ConnState) {
		t.Helper()
		data, _ := result["structuredContent"].(map[string]any)
		if data["device_id"] != "ssh1" || data["conn_state"] != string(want) || ssh.user != 1 || ssh.device != "ssh1" || ssh.state != want {
			t.Fatalf("SSH tool result=%v, executor=%+v, want device ssh1, user 1, state %s", result, ssh, want)
		}
	}
	checkConnection(callSSH("/api/mcp", "ssh_connect", map[string]string{"device_id": "SSH Test"}), proto.Online)
	if result := callSSH("/api/mcp?device=win1", "ssh_disconnect", map[string]string{}); result["isError"] != true || ssh.state != proto.Online {
		t.Fatalf("SSH tool accepted a native Agent: %+v", result)
	}
	if result := callSSH("/api/mcp?device=ssh1", "ssh_disconnect", map[string]string{"host": "unused"}); result["isError"] != true || ssh.state != proto.Online {
		t.Fatalf("SSH tool accepted an extra parameter: %+v", result)
	}
	checkConnection(callSSH("/api/mcp?device=ssh1", "ssh_disconnect", map[string]string{}), proto.Offline)
}
