package workbench

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"sync/atomic"
	"testing"
	"time"

	"ghosthand/backend/internal/db"
	"ghosthand/backend/internal/settings"
	"ghosthand/proto"
)

type chatSSHExecutor struct {
	store *db.Store
}

func (e *chatSSHExecutor) IsSSHDevice(_ context.Context, id string) bool { return id == "ssh1" }

func (e *chatSSHExecutor) ConnectSSH(ctx context.Context, _ int64, id string) error {
	return e.setState(ctx, id, proto.Offline, proto.Online)
}

func (e *chatSSHExecutor) DisconnectSSH(ctx context.Context, _ int64, id string) error {
	return e.setState(ctx, id, proto.Online, proto.Offline)
}

func (e *chatSSHExecutor) setState(ctx context.Context, id string, before, after proto.ConnState) error {
	return e.store.Write(ctx, func(tx *sql.Tx) error {
		var state proto.ConnState
		if err := tx.QueryRowContext(ctx, "SELECT conn_state FROM devices WHERE id=?", id).Scan(&state); err != nil {
			return err
		}
		if state != before {
			return fmt.Errorf("SSH fixture state = %s, want %s", state, before)
		}
		_, err := tx.ExecContext(ctx, "UPDATE devices SET conn_state=? WHERE id=?", after, id)
		return err
	})
}

func (e *chatSSHExecutor) ExecuteSSHTool(context.Context, string, proto.MCPCall) (proto.MCPResult, error) {
	panic("SSH connection management must run on the controller")
}

func TestChatSSHConnectionTools(t *testing.T) {
	for _, tc := range []struct {
		name, device, source, prompt string
		connectArgs, disconnectArgs  string
		requireDevice                bool
	}{
		{"free chat", FreeChatDeviceID, "chat", "请依次连接并断开 @家里云", `{"device_id":"家里云"}`, `{"device_id":"ssh1"}`, true},
		{"SSH device chat", "ssh1", "brain", "请连接本机 SSH，随后断开", `{}`, `{"device_id":"家里云"}`, false},
		{"mentioned SSH device", "dev66", "brain", "请依次连接并断开 @家里云", `{"device_id":"家里云"}`, `{"device_id":"ssh1"}`, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			testChatSSHConnectionTools(t, brainTask{device: tc.device, source: tc.source, user: 1, prompt: tc.prompt},
				tc.connectArgs, tc.disconnectArgs, tc.requireDevice)
		})
	}
}

func testChatSSHConnectionTools(t *testing.T, task brainTask, connectArgs, disconnectArgs string, requireDevice bool) {
	t.Helper()
	s, ctx := newMentionTestWorkbench(t)
	tools, err := json.Marshal(proto.LinuxTools)
	if err != nil {
		t.Fatal(err)
	}
	if err := s.store.Write(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `INSERT INTO devices
			(id,name,platform,arch,os_version,group_name,conn_state,helper_state,desktop_state,last_seen_at,task_protocol,mcp_tools)
			VALUES ('ssh1','家里云','linux','amd64','Linux','','offline','none','headless',1,2,?)`, string(tools)); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO device_credentials(device_id,token_hash,rotated_at)
			VALUES ('ssh1','ssh-fixture',1)`); err != nil {
			return err
		}
		_, err := tx.ExecContext(ctx, `INSERT INTO device_ssh_credentials(device_id,host,username,secret_ciphertext,enabled,updated_at)
			VALUES ('ssh1','127.0.0.1','fixture',x'00',0,1)`)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	s.SetSSHExecutor(&chatSSHExecutor{store: s.store})

	var requests atomic.Int32
	model := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		type toolDefinition struct {
			Name       string
			Parameters struct{ Required []string }
		}
		var request struct {
			Tools []toolDefinition
			Input []struct {
				Type, Output string
				CallID       string `json:"call_id"`
			}
		}
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
			t.Error(err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		for _, name := range []string{"ssh_connect", "ssh_disconnect"} {
			if !slices.ContainsFunc(request.Tools, func(tool toolDefinition) bool {
				return tool.Name == name && slices.Contains(tool.Parameters.Required, "device_id") == requireDevice
			}) {
				t.Errorf("model request lacks %s with device_id required=%t", name, requireDevice)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
		}
		checkOutput := func(callID string, want proto.ConnState) {
			t.Helper()
			if len(request.Input) == 0 {
				t.Errorf("missing model tool output for %s", callID)
				return
			}
			last := request.Input[len(request.Input)-1]
			var result map[string]string
			if err := json.Unmarshal([]byte(last.Output), &result); err != nil || last.Type != "function_call_output" ||
				last.CallID != callID || result["device_id"] != "ssh1" || result["conn_state"] != string(want) {
				t.Errorf("model tool output = %+v, want %s %s", last, callID, want)
			}
		}
		switch requests.Add(1) {
		case 1:
			_, _ = fmt.Fprintf(w, `{"output":[{"type":"function_call","call_id":"connect","name":"ssh_connect","arguments":%q}]}`, connectArgs)
		case 2:
			checkOutput("connect", proto.Online)
			_, _ = fmt.Fprintf(w, `{"output":[{"type":"function_call","call_id":"disconnect","name":"ssh_disconnect","arguments":%q}]}`, disconnectArgs)
		case 3:
			checkOutput("disconnect", proto.Offline)
			_, _ = io.WriteString(w, `{"output":[{"type":"message","content":[{"type":"output_text","text":"已连接并断开。"}]}]}`)
		default:
			w.WriteHeader(http.StatusInternalServerError)
		}
	}))
	defer model.Close()
	secret := "fixture-key"
	if err := s.config.Save(ctx, 1, settings.LLM, settings.Update{Endpoint: model.URL, Label: "test-model", Secret: &secret}); err != nil {
		t.Fatal(err)
	}
	if err := s.Send(ctx, task.user, task.device, task.prompt, nil); err != nil {
		t.Fatal(err)
	}
	if err := s.store.QueryRowContext(ctx, "SELECT id FROM tasks WHERE device_id=? AND source=?", task.device, task.source).Scan(&task.id); err != nil {
		t.Fatal(err)
	}
	if task.source == "brain" {
		if err := s.dispatchTask(ctx); err != nil {
			t.Fatal(err)
		}
		if task.device == "dev66" {
			// The native Agent must accept the task before its device chat can run.
			frame, err := proto.NewEnvelope(proto.TaskAccepted, proto.TaskRef{TaskID: task.id})
			if err != nil {
				t.Fatal(err)
			}
			if err := s.store.Write(ctx, func(tx *sql.Tx) error {
				return ApplyTaskReport(ctx, tx, task.device, frame, time.Now().UnixMilli())
			}); err != nil {
				t.Fatal(err)
			}
		}
	}
	modelCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	var reply string
	memory := &deviceTurn{memory: new(persistedSession)}
	if task.source == "chat" {
		reply, err = s.runFreeChat(modelCtx, task, memory)
	} else {
		unlock := taskUnlock{service: s, task: task}
		reply, err = s.runLoop(modelCtx, task, &unlock, memory)
	}
	if err != nil || reply != "已连接并断开。" {
		t.Fatalf("chat reply = %q, err = %v", reply, err)
	}
	var completed int
	if err := s.store.QueryRowContext(ctx, `SELECT COUNT(*) FROM task_events WHERE task_id=?
		AND step_name IN ('[家里云] 连接 SSH','[家里云] 断开 SSH') AND status='succeeded'`, task.id).Scan(&completed); err != nil || completed != 2 {
		t.Fatalf("completed SSH task events = %d, err = %v", completed, err)
	}
}
