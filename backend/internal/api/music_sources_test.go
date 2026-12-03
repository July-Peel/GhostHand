package api

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"ghosthand/backend/internal/agents"
	"ghosthand/backend/internal/auth"
	"ghosthand/backend/internal/db"
	"ghosthand/backend/internal/music"
	"ghosthand/proto"
)

func TestPreviewUsesDeviceConfigAndUnsavedParameters(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	dir := t.TempDir()
	store, err := db.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer store.Close()
	if _, err := auth.New(store).Bootstrap(ctx, "admin", "synthetic-admin-password", false); err != nil {
		t.Fatal(err)
	}
	var user int64
	if err := store.QueryRowContext(ctx, "SELECT id FROM users WHERE username='admin'").Scan(&user); err != nil {
		t.Fatal(err)
	}
	fleet, err := agents.New(ctx, store, dir, false)
	if err != nil {
		t.Fatal(err)
	}
	token, err := proto.NewToken()
	if err != nil {
		t.Fatal(err)
	}
	device, err := fleet.Enroll(ctx, proto.Enrollment{
		Key: fleet.NodeKey(), Token: token, MachineID: "44444444444444444444444444444444",
		Name: "Audio preview", Platform: proto.Windows, Arch: "amd64", OSVersion: "Windows 11",
	}, "127.0.0.1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := fleet.AudioService().SetTTS(ctx, device.DeviceID, user, music.TTSInput{}); err != nil {
		t.Fatal(err)
	}
	if _, overridden, err := music.EffectiveTTS(ctx, store, device.DeviceID); err != nil || overridden {
		t.Fatalf("empty update changed device inheritance: overridden=%t err=%v", overridden, err)
	}
	provider, endpoint, voice, rate := "server_proxy", "http://127.0.0.1:1", "zh-CN-XiaoxiaoNeural", "+20%"
	if _, err := fleet.AudioService().SetTTS(ctx, device.DeviceID, user, music.TTSInput{
		Provider: &provider, Endpoint: &endpoint, Voice: &voice, Rate: &rate,
	}); err != nil {
		t.Fatal(err)
	}
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var input map[string]string
		if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
			t.Errorf("decode TTS request: %v", err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		if input["voice"] != voice || input["rate"] != rate || input["pitch"] != "+12Hz" || input["input"] != "试听" {
			t.Errorf("unexpected TTS request: %+v", input)
		}
		_, _ = w.Write([]byte("ID3 test audio"))
	}))
	defer upstream.Close()
	body, _ := json.Marshal(map[string]string{
		"device_id": device.DeviceID, "edge_endpoint": upstream.URL, "pitch": "+12Hz", "text": "试听",
	})
	request := httptest.NewRequest(http.MethodPost, "/api/tts/preview", bytes.NewReader(body)).WithContext(ctx)
	request.Header.Set("Content-Type", "application/json")
	response := httptest.NewRecorder()
	(&Server{store: store}).previewTTS(response, request, auth.Session{}, "")
	if response.Code != http.StatusOK || response.Body.String() != "ID3 test audio" {
		t.Fatalf("preview response: %d %s", response.Code, response.Body)
	}
	cfg, _, err := music.EffectiveTTS(ctx, store, device.DeviceID)
	if err != nil || cfg.EdgeEndpoint != endpoint || cfg.Pitch != "+0Hz" {
		t.Fatalf("preview changed saved config: %+v, %v", cfg, err)
	}
}
