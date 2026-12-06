package api

import (
	"bufio"
	"context"
	"database/sql"
	"errors"
	"fmt"
	"io"
	"mime"
	"net/http"
	"strconv"
	"strings"
	"time"

	"ghosthand/backend/internal/auth"
	"ghosthand/backend/internal/music"
	"ghosthand/proto"
	"ghosthand/proto/edgetts"
)

// A script byte can occupy up to six bytes in a JSON string.
const maxMusicSourceJSON = 6*proto.MaxMusicScript + (32 << 10)

func (s *Server) audioRoutes(mux *http.ServeMux) {
	for pattern, handler := range map[string]sessionHandler{
		"GET /api/music/sources":                               s.listMusicSources,
		"GET /api/music/sources/{id}":                          s.getMusicSource,
		"POST /api/music/sources":                              s.createMusicSource,
		"POST /api/music/sources/{id}/update":                  s.updateMusicSource,
		"POST /api/music/sources/{id}/verify":                  s.verifyMusicSource,
		"POST /api/music/sources/{id}/delete":                  s.deleteMusicSource,
		"POST /api/music/push":                                 s.pushMusic,
		"GET /api/music/devices":                               s.musicDevices,
		"POST /api/devices/{device}/music/resync":              s.resyncMusic,
		"POST /api/devices/{device}/music/sources/{id}/delete": s.removeDeviceMusicSource,
		"GET /api/tts/voices":                                  s.ttsVoices,
		"GET /api/tts/config":                                  s.getTTS,
		"POST /api/tts/config":                                 s.setTTS,
		"POST /api/devices/{device}/tts/config":                s.setTTS,
		"POST /api/tts/preview":                                s.previewTTS,
	} {
		mux.HandleFunc(pattern, s.require(handler))
	}
	mux.HandleFunc("GET /api/agent/music/sources/{id}", s.fetchMusicScript)
	mux.HandleFunc("POST /api/agent/tts/synthesize", s.relayTTS)
}
func audioError(w http.ResponseWriter, r *http.Request, err error) {
	switch {
	case errors.Is(err, sql.ErrNoRows):
		fail(w, 404, "未找到音源或设备。")
	case errors.Is(err, music.ErrInput):
		fail(w, 400, err.Error())
	case errors.Is(err, music.ErrConflict):
		fail(w, 409, err.Error())
	default:
		internalError(w, r, err)
	}
}
func (s *Server) listMusicSources(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	q := r.URL.Query()
	list, err := s.agents.AudioService().List(r.Context(), q.Get("enabled"), q.Get("verify_status"))
	if err != nil {
		audioError(w, r, err)
		return
	}
	writeJSON(w, 200, list)
}
func (s *Server) getMusicSource(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	source, err := s.agents.AudioService().Get(r.Context(), r.PathValue("id"))
	if err != nil {
		audioError(w, r, err)
		return
	}
	writeJSON(w, 200, source)
}
func (s *Server) createMusicSource(w http.ResponseWriter, r *http.Request, session auth.Session, _ string) {
	var input music.SourceInput
	media, _, _ := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if media == "multipart/form-data" {
		const maxUpload = proto.MaxMusicScript + (32 << 10)
		r.Body = http.MaxBytesReader(w, r.Body, maxUpload)
		if err := r.ParseMultipartForm(maxUpload); err != nil {
			fail(w, 400, "音源上传无效或过大。")
			return
		}
		defer r.MultipartForm.RemoveAll()
		file, header, err := r.FormFile("file")
		if err != nil {
			fail(w, 400, "请选择 .js 音源文件。")
			return
		}
		defer file.Close()
		if !strings.HasSuffix(strings.ToLower(header.Filename), ".js") {
			fail(w, 400, "请选择 .js 音源文件。")
			return
		}
		raw, err := io.ReadAll(io.LimitReader(file, proto.MaxMusicScript+1))
		if err != nil {
			fail(w, 400, "无法读取音源文件。")
			return
		}
		script := string(raw)
		input.Script = &script
		input.VerifyDevice = r.FormValue("verify_device_id")
		if name := r.FormValue("name"); name != "" {
			input.Name = &name
		}
		if rawPriority := r.FormValue("priority"); rawPriority != "" {
			priority, err := strconv.Atoi(rawPriority)
			if err != nil {
				fail(w, 400, "优先级无效。")
				return
			}
			input.Priority = &priority
		}
		if raw := r.FormValue("auto_verify"); raw != "" {
			value, err := strconv.ParseBool(raw)
			if err != nil {
				fail(w, 400, "auto_verify 必须是布尔值。")
				return
			}
			input.AutoVerify = &value
		}
	} else if !readJSONLimited(w, r, &input, maxMusicSourceJSON) {
		return
	}
	if (input.AutoVerify == nil || *input.AutoVerify) && input.VerifyDevice != "" && !s.agents.CanVerifyMusic(input.VerifyDevice) {
		fail(w, 409, "所选节点已离线或需要升级 Core。")
		return
	}
	source, err := s.agents.AudioService().Create(r.Context(), session.UserID, input)
	if err != nil {
		audioError(w, r, err)
		return
	}
	writeJSON(w, 201, source)
}
func (s *Server) updateMusicSource(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	var input music.SourceInput
	if !readJSONLimited(w, r, &input, maxMusicSourceJSON) {
		return
	}
	if (input.Script != nil || input.Refetch) && (input.AutoVerify == nil || *input.AutoVerify) &&
		input.VerifyDevice != "" && !s.agents.CanVerifyMusic(input.VerifyDevice) {
		fail(w, 409, "所选节点已离线或需要升级 Core。")
		return
	}
	source, devices, err := s.agents.AudioService().Update(r.Context(), r.PathValue("id"), input)
	if err != nil {
		audioError(w, r, err)
		return
	}
	writeJSON(w, 200, struct {
		music.Source
		Devices []string `json:"affected_devices"`
	}{source, devices})
}
func readOptionalMusicJSON(w http.ResponseWriter, r *http.Request, target any) bool {
	if r.Body == nil || r.Body == http.NoBody {
		return true
	}
	buffer := bufio.NewReader(r.Body)
	if _, err := buffer.Peek(1); err != nil {
		if errors.Is(err, io.EOF) {
			return true
		}
		fail(w, 400, "无法读取请求内容。")
		return false
	}
	r.Body = struct {
		io.Reader
		io.Closer
	}{buffer, r.Body}
	return readJSON(w, r, target)
}
func (s *Server) verifyMusicSource(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	var input music.VerifyInput
	if !readOptionalMusicJSON(w, r, &input) {
		return
	}
	if input.DeviceID != "" && !s.agents.CanVerifyMusic(input.DeviceID) {
		fail(w, 409, "所选节点已离线或需要升级 Core。")
		return
	}
	done, err := s.agents.AudioService().Verify(r.Context(), r.PathValue("id"), input)
	if err != nil {
		audioError(w, r, err)
		return
	}
	if r.URL.Query().Get("sync") == "1" {
		timer := time.NewTimer(30 * time.Second)
		defer timer.Stop()
		select {
		case <-r.Context().Done():
			return
		case <-timer.C:
		case report, ok := <-done:
			if ok {
				writeJSON(w, 200, report)
				return
			}
		}
	}
	writeJSON(w, 202, map[string]string{"source_id": r.PathValue("id"), "verify_status": "running"})
}
func (s *Server) deleteMusicSource(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	var input struct {
		Sync bool `json:"sync_affected_devices"`
	}
	if !readOptionalMusicJSON(w, r, &input) {
		return
	}
	devices, err := s.agents.AudioService().Delete(r.Context(), r.PathValue("id"), input.Sync)
	if err != nil {
		audioError(w, r, err)
		return
	}
	if input.Sync {
		for _, d := range devices {
			s.agents.WakeAudio(d, false)
		}
	}
	writeJSON(w, 200, map[string]any{"affected_devices": devices})
}
func (s *Server) musicDevices(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	devices, err := music.Devices(r.Context(), s.store, r.URL.Query().Get("platform"))
	if err != nil {
		audioError(w, r, err)
		return
	}
	for i := range devices {
		devices[i].VerifyReady = s.agents.CanVerifyMusic(devices[i].ID)
	}
	writeJSON(w, 200, devices)
}
func (s *Server) pushMusic(w http.ResponseWriter, r *http.Request, session auth.Session, _ string) {
	var input music.PushInput
	if !readJSON(w, r, &input) {
		return
	}
	id, err := proto.NewID()
	if err != nil {
		audioError(w, r, err)
		return
	}
	results, err := s.agents.AudioService().Push(r.Context(), session.UserID, input, s.agents.AudioOnline)
	if err != nil {
		audioError(w, r, err)
		return
	}
	for _, d := range results {
		if d.State != "skipped_offline" {
			s.agents.WakeAudio(d.ID, false)
		}
	}
	writeJSON(w, 200, map[string]any{"push_id": "mp_" + id, "results": results})
}
func (s *Server) resyncMusic(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	id := r.PathValue("device")
	if err := s.agents.AudioService().Resync(r.Context(), id, s.agents.AudioOnline(id)); err != nil {
		audioError(w, r, err)
		return
	}
	s.agents.WakeAudio(id, false)
	writeJSON(w, 202, map[string]string{"device_id": id})
}

func (s *Server) removeDeviceMusicSource(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	deviceID := r.PathValue("device")
	device, wake, err := s.agents.AudioService().RemoveDeviceSource(
		r.Context(), deviceID, r.PathValue("id"), s.agents.AudioOnline(deviceID),
	)
	if err != nil {
		audioError(w, r, err)
		return
	}
	// The node may have connected while the removal was being committed.
	if wake || s.agents.AudioOnline(deviceID) {
		s.agents.WakeAudio(deviceID, false)
	}
	device.VerifyReady = s.agents.CanVerifyMusic(deviceID)
	writeJSON(w, http.StatusOK, device)
}

func (s *Server) fetchMusicScript(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		w.Header().Set("Allow", http.MethodGet)
		w.WriteHeader(http.StatusMethodNotAllowed)
		return
	}
	q := r.URL.Query()
	script, err := s.agents.AudioScript(r.Context(), r.Header.Get("X-GhostHand-Device"), bearer(r), r.PathValue("id"), q.Get("sha256"), q.Get("operation"), q.Get("nonce"), q.Get("expires"), q.Get("signature"))
	if err != nil {
		agentError(w, r, err)
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Cache-Control", "no-store")
	_, _ = io.WriteString(w, script)
}
func (s *Server) ttsVoices(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	locale := r.URL.Query().Get("locale")
	if r.URL.Query().Get("refresh") == "1" {
		config, _, err := music.EffectiveTTS(r.Context(), s.store, "")
		if err != nil {
			audioError(w, r, err)
			return
		}
		ctx, cancel := context.WithTimeout(r.Context(), 12*time.Second)
		defer cancel()
		if config.Provider == "server_proxy" && strings.HasPrefix(config.EdgeEndpoint, "wss://") {
			config.Provider = "edge_tts"
		}
		voices, err := (edgetts.Client{Config: config}).OnlineVoices(ctx, locale)
		if err != nil {
			fail(w, 502, err.Error())
			return
		}
		writeJSON(w, 200, voices)
		return
	}
	writeJSON(w, 200, edgetts.Voices(locale))
}
func (s *Server) getTTS(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	ctx := r.Context()
	config, _, err := music.EffectiveTTS(ctx, s.store, "")
	if err != nil {
		audioError(w, r, err)
		return
	}
	devices, err := music.Devices(ctx, s.store, "")
	if err != nil {
		audioError(w, r, err)
		return
	}
	result := []map[string]any{}
	for _, d := range devices {
		cfg, override, err := music.EffectiveTTS(ctx, s.store, d.ID)
		if err != nil {
			audioError(w, r, err)
			return
		}
		var hash, lastError string
		var syncedAt int64
		err = s.store.QueryRowContext(ctx, `SELECT config_sha256,error,synced_at FROM device_tts_sync_state WHERE device_id=?`, d.ID).Scan(&hash, &lastError, &syncedAt)
		if err != nil && !errors.Is(err, sql.ErrNoRows) {
			audioError(w, r, err)
			return
		}
		result = append(result, map[string]any{"device_id": d.ID, "device_name": d.Name, "inherit_global": !override, "config": cfg,
			"synced": hash == cfg.ConfigSHA256 && lastError == "", "synced_at": syncedAt, "error": lastError})
	}
	writeJSON(w, 200, map[string]any{"global": config, "devices": result})
}
func (s *Server) setTTS(w http.ResponseWriter, r *http.Request, session auth.Session, _ string) {
	var input music.TTSInput
	if !readJSON(w, r, &input) {
		return
	}
	ctx := r.Context()
	id := r.PathValue("device")
	config, err := s.agents.AudioService().SetTTS(ctx, id, session.UserID, input)
	if err != nil {
		audioError(w, r, err)
		return
	}
	if id != "" {
		s.agents.WakeAudio(id, true)
	} else if input.Push == nil || *input.Push {
		devices, err := music.Devices(ctx, s.store, "")
		if err != nil {
			audioError(w, r, err)
			return
		}
		for _, d := range devices {
			s.agents.WakeAudio(d.ID, true)
		}
	}
	writeJSON(w, 200, config)
}
func (s *Server) relayTTS(w http.ResponseWriter, r *http.Request) {
	device := r.Header.Get("X-GhostHand-Device")
	if err := s.agents.AudioPeer(r.Context(), device, bearer(r)); err != nil {
		agentError(w, r, err)
		return
	}
	config, _, err := music.EffectiveTTS(r.Context(), s.store, device)
	if err != nil {
		audioError(w, r, err)
		return
	}
	if config.Provider != "server_proxy" || !strings.HasPrefix(config.EdgeEndpoint, "wss://") {
		fail(w, 403, "该设备未启用控制器语音中转。")
		return
	}
	var input struct{ Text, Style, Voice, Rate, Pitch string }
	if !readJSON(w, r, &input) {
		return
	}
	if len([]rune(input.Text)) > 300 || strings.TrimSpace(input.Text) == "" {
		fail(w, 400, "单段朗读文本须为 1–300 字。")
		return
	}
	switch input.Style {
	case "default", "poetry", "document", "news":
	default:
		fail(w, 400, "无效的朗读样式。")
		return
	}
	config.Provider = "edge_tts"
	if input.Voice != "" {
		config.Voice = edgetts.VoiceID(input.Voice)
	}
	if input.Rate != "" {
		config.Rate = input.Rate
	}
	if input.Pitch != "" {
		config.Pitch = input.Pitch
	}
	if err := edgetts.ValidateConfig(config); err != nil {
		fail(w, 400, err.Error())
		return
	}
	chunk, err := (edgetts.Client{Config: config}).Synthesize(r.Context(), input.Text, input.Style)
	if err != nil {
		fail(w, 502, err.Error())
		return
	}
	chunk.Voice = config.Voice
	writeJSON(w, 200, chunk)
}

func (s *Server) previewTTS(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	var input struct {
		music.TTSInput
		DeviceID string `json:"device_id"`
		Text     string `json:"text"`
	}
	if !readJSON(w, r, &input) {
		return
	}
	if input.DeviceID != "" {
		var exists bool
		err := s.store.QueryRowContext(r.Context(), `SELECT EXISTS(SELECT 1 FROM devices WHERE id=? AND is_demo=0 AND platform IN('windows','android'))`, input.DeviceID).Scan(&exists)
		if err != nil {
			audioError(w, r, err)
			return
		}
		if !exists {
			audioError(w, r, sql.ErrNoRows)
			return
		}
	}
	config, _, err := music.EffectiveTTS(r.Context(), s.store, input.DeviceID)
	if err != nil {
		audioError(w, r, err)
		return
	}
	if input.Voice != nil && *input.Voice == "" {
		input.Voice = nil
	}
	if input.Rate != nil && *input.Rate == "" {
		input.Rate = nil
	}
	input.Apply(&config)
	if input.Text == "" {
		input.Text = "君不见，黄河之水天上来。"
	}
	if len([]rune(input.Text)) > 300 {
		fail(w, 400, "试听文本最多 300 字。")
		return
	}
	if err := edgetts.ValidateConfig(config); err != nil {
		fail(w, 400, err.Error())
		return
	}
	if config.Provider == "server_proxy" && strings.HasPrefix(config.EdgeEndpoint, "wss://") {
		config.Provider = "edge_tts"
	}
	chunk, err := (edgetts.Client{Config: config}).Synthesize(r.Context(), input.Text, "default")
	if err != nil {
		fail(w, 502, fmt.Sprintf("试听失败。%v", err))
		return
	}
	w.Header().Set("Content-Type", "audio/mpeg")
	_, _ = w.Write(chunk.Audio)
}
