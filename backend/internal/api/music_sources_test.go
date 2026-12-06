package api

import (
	"bytes"
	"context"
	"database/sql"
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

func TestRemoveDeviceMusicSourceRoute(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	store, err := db.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer store.Close()
	authentication := auth.New(store)
	const password = "synthetic-admin-password"
	if _, err := authentication.Bootstrap(ctx, "admin", password, false); err != nil {
		t.Fatal(err)
	}
	_, token, err := authentication.Login(ctx, "admin", password, "127.0.0.1", "test")
	if err != nil {
		t.Fatal(err)
	}
	fleet, err := agents.New(ctx, store, dir, false)
	if err != nil {
		t.Fatal(err)
	}
	const script = "synthetic source script"
	source := proto.MusicSourceItem{ID: "source", Name: "Source", Version: "1.0", Priority: 100, Script: script, SHA256: proto.SHA256([]byte(script))}
	if err := store.Write(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `INSERT INTO devices
			(id,name,platform,arch,os_version,group_name,conn_state,helper_state,desktop_state,last_seen_at) VALUES
			('win','Windows','windows','amd64','Windows','', 'offline','ready','unlocked',1),
			('linux','Linux','linux','amd64','Linux','', 'offline','none','headless',1)`); err != nil {
			return err
		}
		_, err := music.SetDesired(ctx, tx, "win", []proto.MusicSourceItem{source}, "pending_offline")
		return err
	}); err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	(&Server{store: store, auth: authentication, agents: fleet}).audioRoutes(mux)
	request := func(method, path, session, csrf string) *httptest.ResponseRecorder {
		r := httptest.NewRequest(method, path, bytes.NewBufferString("{}")).WithContext(ctx)
		if session != "" {
			r.AddCookie(&http.Cookie{Name: cookieName(false), Value: session})
		}
		r.Header.Set("X-CSRF-Token", csrf)
		response := httptest.NewRecorder()
		mux.ServeHTTP(response, r)
		return response
	}
	csrf := auth.CSRF(token)
	list := request(http.MethodGet, "/api/music/devices", token, "")
	var devices []music.Device
	if err := json.Unmarshal(list.Body.Bytes(), &devices); err != nil || list.Code != http.StatusOK || len(devices) != 1 ||
		len(devices[0].Desired) != 1 || devices[0].Desired[0] != (music.DesiredSource{
		ID: source.ID, Name: source.Name, Version: source.Version, Priority: source.Priority, SHA256: source.SHA256,
	}) || bytes.Contains(list.Body.Bytes(), []byte(`"script"`)) || bytes.Contains(list.Body.Bytes(), []byte(script)) {
		t.Fatalf("device list: %d %s, err=%v", list.Code, list.Body.String(), err)
	}
	for _, tc := range []struct {
		device, source, session, csrf string
		status                        int
	}{
		{"win", "source", "", "", http.StatusUnauthorized},
		{"win", "source", token, "", http.StatusForbidden},
		{"missing", "source", token, csrf, http.StatusNotFound},
		{"linux", "source", token, csrf, http.StatusNotFound},
		{"win", "missing", token, csrf, http.StatusNotFound},
		{"win", "source", token, csrf, http.StatusOK},
	} {
		path := "/api/devices/" + tc.device + "/music/sources/" + tc.source + "/delete"
		response := request(http.MethodPost, path, tc.session, tc.csrf)
		if response.Code != tc.status {
			t.Fatalf("POST %s = %d, want %d: %s", path, response.Code, tc.status, response.Body.String())
		}
		if tc.status == http.StatusOK {
			var device music.Device
			if err := json.Unmarshal(response.Body.Bytes(), &device); err != nil || device.ID != "win" ||
				device.State != "pending_offline" || device.Desired == nil || len(device.Desired) != 0 {
				t.Fatalf("remove response: %s, err=%v", response.Body.String(), err)
			}
		}
	}
}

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
