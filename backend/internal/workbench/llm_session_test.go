package workbench

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"testing"
	"time"

	"ghosthand/backend/internal/db"
	"ghosthand/backend/internal/settings"
	"ghosthand/proto"
)

type modelSessionRequest struct {
	Key          string `json:"prompt_cache_key"`
	Model        string
	Instructions string
	Input        []json.RawMessage
	Tools        json.RawMessage
}

func readSessionRequest(t *testing.T, r *http.Request) modelSessionRequest {
	t.Helper()
	var request modelSessionRequest
	if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
		t.Error(err)
	}
	if !strings.HasPrefix(request.Key, "gh_") || len(request.Key) > 64 {
		t.Errorf("invalid session key %q", request.Key)
	}
	for _, header := range []string{"X-Session-ID", "Session_id", "X-Session-Affinity"} {
		if r.Header.Get(header) != request.Key {
			t.Errorf("%s did not match session key", header)
		}
	}
	return request
}

func setSessionModel(t *testing.T, s *Service, endpoint, model string) {
	t.Helper()
	key := "fixture"
	if err := s.config.Save(t.Context(), 1, settings.LLM,
		settings.Update{Endpoint: endpoint, Label: model, Secret: &key}); err != nil {
		t.Fatal(err)
	}
}

func runSessionMessage(t *testing.T, s *Service, device, prompt string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	if err := s.Send(ctx, 1, device, prompt, nil); err != nil {
		t.Fatal(err)
	}
	var task brainTask
	if err := s.store.QueryRowContext(ctx, `SELECT id,device_id,prompt,title,source,created_by FROM tasks
		WHERE device_id=? ORDER BY rowid DESC LIMIT 1`, device).Scan(&task.id, &task.device, &task.prompt, &task.title, &task.source, &task.user); err != nil {
		t.Fatal(err)
	}
	if task.source == "brain" {
		if err := s.store.Write(ctx, func(tx *sql.Tx) error {
			_, err := tx.ExecContext(ctx, `UPDATE tasks SET state='running' WHERE id=?`, task.id)
			return err
		}); err != nil {
			t.Fatal(err)
		}
	}
	s.runBrain(ctx, task)
}

func takeSessionRequest(t *testing.T, requests <-chan modelSessionRequest) modelSessionRequest {
	t.Helper()
	select {
	case request := <-requests:
		return request
	case <-time.After(5 * time.Second):
		t.Fatal("model request did not arrive")
		return modelSessionRequest{}
	}
}

func TestPersistentSessionAcrossRestartModelChangeAndClear(t *testing.T) {
	for _, device := range []string{"dev66", FreeChatDeviceID} {
		t.Run(device, func(t *testing.T) {
			s, ctx := newMentionTestWorkbench(t)
			requests := make(chan modelSessionRequest, 8)
			model := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests <- readSessionRequest(t, r)
				_, _ = io.WriteString(w, `{"output":[{"type":"reasoning","encrypted_content":"opaque-old-model"},
					{"type":"message","role":"assistant","content":[{"type":"output_text","text":"confirmed"}]}],
					"usage":{"input_tokens":5000,"output_tokens":5,"input_tokens_details":{"cached_tokens":4000}}}`)
			}))
			defer model.Close()

			setSessionModel(t, s, model.URL, "first")
			runSessionMessage(t, s, device, "remember the directory")
			first := takeSessionRequest(t, requests)
			var snapshot string
			if err := s.store.QueryRowContext(ctx, `SELECT input_json FROM device_llm_sessions WHERE device_id=?`, device).Scan(&snapshot); err != nil {
				t.Fatal(err)
			}
			var firstInput []json.RawMessage
			if err := json.Unmarshal([]byte(snapshot), &firstInput); err != nil {
				t.Fatal(err)
			}
			if len(firstInput) != 3 || !bytes.Equal(firstInput[0], first.Input[0]) {
				t.Fatal("first turn did not preserve the request prefix")
			}

			reopened, err := db.Open(ctx, s.dataDir)
			if err != nil {
				t.Fatal(err)
			}
			defer reopened.Close()
			config, err := settings.New(ctx, reopened, s.dataDir)
			if err != nil {
				t.Fatal(err)
			}
			cold, err := New(reopened, config, s.dataDir, false)
			if err != nil {
				t.Fatal(err)
			}
			runSessionMessage(t, cold, device, "now check @西班牙")
			second := takeSessionRequest(t, requests)
			if second.Key != first.Key || len(second.Input) != 4 || !reflect.DeepEqual(second.Input[:3], firstInput) ||
				!bytes.Equal(first.Tools, second.Tools) || first.Instructions != second.Instructions {
				t.Fatal("cold session did not restore the exact prefix and route")
			}
			page, err := cold.Messages(ctx, device, 0)
			if err != nil || page.LLMSession == nil || page.LLMSession.CachedTokens != 4000 || page.LLMSession.CacheHitRate != 0.8 {
				t.Fatalf("unexpected session metrics: %+v, %v", page.LLMSession, err)
			}

			setSessionModel(t, cold, model.URL, "second")
			runSessionMessage(t, cold, device, "continue after switching")
			switched := takeSessionRequest(t, requests)
			input, _ := json.Marshal(switched.Input)
			if switched.Key == first.Key || switched.Model != "second" || bytes.Contains(input, []byte("opaque-old-model")) ||
				!bytes.Contains(input, []byte("remember the directory")) || !bytes.Contains(input, []byte("confirmed")) {
				t.Fatal("model change did not migrate the readable conversation")
			}

			if err := cold.ClearMessages(ctx, 1, device); err != nil {
				t.Fatal(err)
			}
			if err := reopened.QueryRowContext(ctx, `SELECT input_json FROM device_llm_sessions WHERE device_id=?`, device).
				Scan(&snapshot); err != sql.ErrNoRows {
				t.Fatalf("cleared session lookup: %v", err)
			}
			runSessionMessage(t, cold, device, "new conversation")
			reset := takeSessionRequest(t, requests)
			if reset.Key == switched.Key || len(reset.Input) != 1 {
				t.Fatal("clear reused a prior session")
			}
		})
	}
}

func TestFailedTurnRollsBackToolCall(t *testing.T) {
	s, _ := newMentionTestWorkbench(t)
	requests := make(chan modelSessionRequest, 10)
	model := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		request := readSessionRequest(t, r)
		requests <- request
		raw, _ := json.Marshal(request.Input)
		switch {
		case bytes.Contains(raw, []byte("partial_call")):
			w.WriteHeader(http.StatusInternalServerError)
		case bytes.Contains(raw, []byte("interrupted task")):
			_, _ = io.WriteString(w, `{"output":[{"type":"function_call","name":"unknown","call_id":"partial_call","arguments":"{}"}]}`)
		default:
			_, _ = io.WriteString(w, `{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"confirmed"}]}]}`)
		}
	}))
	defer model.Close()
	setSessionModel(t, s, model.URL, "test-model")
	runSessionMessage(t, s, FreeChatDeviceID, "saved fact")
	first := takeSessionRequest(t, requests)
	runSessionMessage(t, s, FreeChatDeviceID, "interrupted task")
	takeSessionRequest(t, requests)
	takeSessionRequest(t, requests)
	runSessionMessage(t, s, FreeChatDeviceID, "next turn")
	after := takeSessionRequest(t, requests)
	raw, _ := json.Marshal(after.Input)
	if after.Key != first.Key || len(after.Input) != 3 || !bytes.Contains(raw, []byte("saved fact")) ||
		bytes.Contains(raw, []byte("interrupted task")) || bytes.Contains(raw, []byte("partial_call")) {
		t.Fatalf("failed turn polluted persisted history: %s", raw)
	}
}

func TestClearStopsInFlightSession(t *testing.T) {
	s, ctx := newMentionTestWorkbench(t)
	started := make(chan struct{})
	cancelled := make(chan struct{})
	model := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_ = readSessionRequest(t, r)
		close(started)
		<-r.Context().Done()
		close(cancelled)
	}))
	defer model.Close()
	setSessionModel(t, s, model.URL, "test-model")
	if err := s.Send(ctx, 1, FreeChatDeviceID, "cancel me", nil); err != nil {
		t.Fatal(err)
	}
	task := brainTask{device: FreeChatDeviceID, source: "chat", user: 1, prompt: "cancel me"}
	if err := s.store.QueryRowContext(ctx, `SELECT id FROM tasks WHERE device_id=?`, task.device).Scan(&task.id); err != nil {
		t.Fatal(err)
	}
	runCtx, stop := context.WithTimeout(ctx, 10*time.Second)
	defer stop()
	done := make(chan struct{})
	go func() {
		defer close(done)
		s.runBrain(runCtx, task)
	}()
	select {
	case <-started:
	case <-runCtx.Done():
		t.Fatal("model request did not start")
	}
	if err := s.ClearMessages(ctx, 1, task.device); err != nil {
		t.Fatal(err)
	}
	select {
	case <-cancelled:
	case <-runCtx.Done():
		t.Fatal("clearing the chat did not cancel its request")
	}
	select {
	case <-done:
	case <-runCtx.Done():
		t.Fatal("cancelled task did not exit")
	}
	var count int
	if err := s.store.QueryRowContext(ctx, `SELECT COUNT(*) FROM device_llm_sessions WHERE device_id=?`, task.device).Scan(&count); err != nil || count != 0 {
		t.Fatalf("cleared task restored its session: rows=%d, error=%v", count, err)
	}
}

func TestQueuedFreeChatUsesLatestCommittedTurn(t *testing.T) {
	s, ctx := newMentionTestWorkbench(t)
	requests := make(chan modelSessionRequest, 2)
	firstReply := make(chan struct{})
	model := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		request := readSessionRequest(t, r)
		requests <- request
		if len(request.Input) == 1 {
			select {
			case <-firstReply:
			case <-r.Context().Done():
				return
			}
		}
		_, _ = io.WriteString(w, `{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"confirmed"}]}]}`)
	}))
	defer model.Close()
	setSessionModel(t, s, model.URL, "test-model")
	if err := s.Send(ctx, 1, FreeChatDeviceID, "first message", nil); err != nil {
		t.Fatal(err)
	}
	runCtx, stop := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() {
		defer close(done)
		s.RunBrain(runCtx)
	}()
	defer func() {
		stop()
		<-done
	}()
	first := takeSessionRequest(t, requests)
	if err := s.Send(ctx, 1, FreeChatDeviceID, "queued message", nil); err != nil {
		t.Fatal(err)
	}
	close(firstReply)
	second := takeSessionRequest(t, requests)
	if first.Key != second.Key || len(second.Input) != 3 || !bytes.Equal(first.Input[0], second.Input[0]) ||
		!bytes.Contains(second.Input[1], []byte("confirmed")) || !bytes.Contains(second.Input[2], []byte("queued message")) {
		t.Fatal("queued task did not inherit the committed turn")
	}
}

func TestQuickCommandResultAppendsToNextTurn(t *testing.T) {
	s, ctx := newMentionTestWorkbench(t)
	requests := make(chan modelSessionRequest, 4)
	model := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		requests <- readSessionRequest(t, r)
		_, _ = io.WriteString(w, `{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"confirmed"}]}]}`)
	}))
	defer model.Close()
	setSessionModel(t, s, model.URL, "test-model")
	const device = "dev66"
	runSessionMessage(t, s, device, "hello")
	first := takeSessionRequest(t, requests)
	if err := s.Send(ctx, 1, device, "/info", nil); err != nil {
		t.Fatal(err)
	}
	if err := s.store.Write(ctx, func(tx *sql.Tx) error {
		var id string
		if err := tx.QueryRowContext(ctx, `SELECT id FROM tasks WHERE device_id=? AND source='quick'`, device).Scan(&id); err != nil {
			return err
		}
		result := proto.TaskResultPayload{
			TaskID: id, State: proto.Succeeded,
			Result: json.RawMessage(`{"battery_pct":85,"memory":{"total_bytes":8589934592,"available_bytes":123456789}}`),
		}
		now := time.Now().UnixMilli()
		if err := publishResult(ctx, tx, device, proto.DeviceInfo, result, now); err != nil {
			return err
		}
		return finishTask(ctx, tx, id, proto.Succeeded, "", now)
	}); err != nil {
		t.Fatal(err)
	}
	runSessionMessage(t, s, device, "why is memory high?")
	second := takeSessionRequest(t, requests)
	if len(second.Input) != 3 || !bytes.Equal(second.Input[0], first.Input[0]) ||
		!bytes.Contains(second.Input[2], []byte("/info")) || !bytes.Contains(second.Input[2], []byte("123456789")) {
		t.Fatal("quick command result was not attached to the next user message")
	}
	runSessionMessage(t, s, device, "continue")
	third := takeSessionRequest(t, requests)
	if len(third.Input) != 5 || bytes.Contains(third.Input[4], []byte("123456789")) {
		t.Fatal("quick command result was appended more than once")
	}
}
