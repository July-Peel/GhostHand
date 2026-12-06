package brain

import (
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
)

func TestCompactionTiers(t *testing.T) {
	for _, tier := range []string{"native", "summary", "hard"} {
		t.Run(tier, func(t *testing.T) {
			var compactCalls, summaryCalls atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var body struct {
					Input []json.RawMessage
					Tools json.RawMessage
					Key   string `json:"prompt_cache_key"`
				}
				if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
					t.Error(err)
					w.WriteHeader(400)
					return
				}
				for _, header := range []string{"X-Session-ID", "Session_id", "X-Session-Affinity"} {
					if r.Header.Get(header) != "gh_fixture" || body.Key != "gh_fixture" {
						t.Errorf("missing compaction affinity: %s", header)
					}
				}
				switch r.URL.Path {
				case "/v1/responses/compact":
					compactCalls.Add(1)
					if tier == "native" {
						_, _ = io.WriteString(w, `{"output":[{"type":"compaction","encrypted_content":"opaque"}]}`)
					} else {
						w.WriteHeader(http.StatusNotFound)
					}
				case "/v1/responses":
					summaryCalls.Add(1)
					if len(body.Tools) > 0 || !strings.Contains(string(body.Input[len(body.Input)-1]), summaryPrompt) {
						t.Error("summary did not use an instruction at the end of tool-free input")
					}
					if tier == "hard" {
						w.WriteHeader(http.StatusInternalServerError)
					} else {
						_, _ = io.WriteString(w, `{"output":[{"type":"message","content":[{"type":"output_text","text":"old context"}]}]}`)
					}
				default:
					t.Errorf("unexpected path %s", r.URL.Path)
					w.WriteHeader(404)
				}
			}))
			defer server.Close()

			var session Session
			if err := session.Configure(server.URL, "", "test-model", "", nil); err != nil {
				t.Fatal(err)
			}
			session.ResetRoute("gh_fixture")
			for _, id := range []string{"old", "newer", "latest"} {
				session.AppendUserTurn(id+" "+strings.Repeat("x", 4000), nil)
				session.input = append(session.input, map[string]any{"type": "function_call", "call_id": id})
				session.Return([]Call{{ID: id}}, []Observation{{Text: strings.Repeat("result", 2000)}})
				session.FinishTurn()
			}
			session.AppendUserTurn("current", nil)
			before := append([]any(nil), session.input...)
			if !session.Compact(t.Context(), 10000) || session.State().CompactionCount != 1 || !completeToolPairs(session.input) {
				t.Fatal("expected a complete compacted session")
			}
			if compactCalls.Load() != 1 || !reflect.DeepEqual(session.input[len(session.input)-1], before[len(before)-1]) {
				t.Fatal("compaction changed the active user turn")
			}
			switch tier {
			case "native":
				if summaryCalls.Load() != 0 || !session.HasOpaqueMemory() || len(session.input) != 2 {
					t.Fatalf("unexpected native result: %+v", session.State())
				}
			case "summary":
				if summaryCalls.Load() != 1 || session.State().CompactSupported != Unsupported ||
					!reflect.DeepEqual(session.input[1:], before[3:]) {
					t.Fatal("summary must keep the last two completed turns and active turn intact")
				}
			case "hard":
				if summaryCalls.Load() != 1 || len(session.input) != 4 ||
					itemFields(session.input[2]).CallID != "latest" || len(itemFields(session.input[2]).Output) > 2048 {
					t.Fatal("hard fallback failed to retain and trim the newest completed turn")
				}
			}
		})
	}
}

func TestContextOverflowTriggersOneRetry(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch calls.Add(1) {
		case 1:
			w.WriteHeader(http.StatusRequestEntityTooLarge)
			_, _ = io.WriteString(w, `{"error":{"code":"context_length_exceeded"}}`)
		case 2:
			if r.URL.Path != "/v1/responses/compact" {
				t.Error("expected compaction after overflow")
			}
			_, _ = io.WriteString(w, `{"output":[{"type":"compaction","encrypted_content":"opaque"}]}`)
		case 3:
			_, _ = io.WriteString(w, `{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],
				"usage":{"input_tokens":5000,"output_tokens":4,"input_tokens_details":{"cached_tokens":4000}}}`)
		default:
			t.Error("retried context overflow more than once")
			w.WriteHeader(500)
		}
	}))
	defer server.Close()
	s, err := New(server.URL, "", "test-model", strings.Repeat("old ", 1000), nil)
	if err != nil {
		t.Fatal(err)
	}
	s.ResetRoute("gh_fixture")
	s.FinishTurn()
	s.AppendUserTurn("continue", nil)
	turn, err := s.NextWithCompaction(t.Context(), 0)
	if err != nil || turn.Text != "done" || calls.Load() != 3 || s.State().Last.CachedTokens != 4000 {
		t.Fatalf("retry result = %+v, %v, state = %+v", turn, err, s.State())
	}
}

func TestCacheKeyCompatibility(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body map[string]json.RawMessage
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Error(err)
		}
		n := calls.Add(1)
		if (body["prompt_cache_key"] != nil) != (n == 1) || r.Header.Get("X-Session-ID") != "gh_fixture" {
			t.Error("unexpected cache key or session header")
		}
		if n == 1 {
			w.WriteHeader(http.StatusUnprocessableEntity)
			_, _ = io.WriteString(w, `{"error":{"param":"prompt_cache_key","code":"unknown_parameter"}}`)
			return
		}
		_, _ = io.WriteString(w, `{"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}`)
	}))
	defer server.Close()
	s, err := New(server.URL, "", "test-model", "hello", nil)
	if err != nil {
		t.Fatal(err)
	}
	s.ResetRoute("gh_fixture")
	for i := 0; i < 2; i++ {
		if _, err := s.Next(t.Context()); err != nil {
			t.Fatal(err)
		}
	}
	if calls.Load() != 3 || s.State().CacheKeySupported != Unsupported {
		t.Fatal("compatibility decision was not reused")
	}
}
