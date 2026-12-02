package api

import (
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"fmt"
	"net/http"
	"time"

	"ghosthand/backend/internal/agents"
	"ghosthand/backend/internal/auth"
)

func (s *Server) androidInstallerRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /api/pairing/android/files", s.require(s.androidInstallerStatus))
	mux.HandleFunc("POST /api/pairing/android/files/{name}", s.require(s.uploadAndroidInstallerFile))
	mux.HandleFunc("GET /api/pairing/android/download/{name}", s.downloadAndroidInstallerFile)
}

func (s *Server) androidInstallerStatus(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	files, err := s.agents.AndroidInstallerFiles()
	if err != nil {
		internalError(w, r, err)
		return
	}
	writeJSON(w, http.StatusOK, files)
}

func (s *Server) uploadAndroidInstallerFile(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
	if r.Header.Get("Content-Type") != "application/octet-stream" {
		fail(w, http.StatusUnsupportedMediaType, "请上传 Android ARM64 Core、APK 或 Root 模块 ZIP。")
		return
	}
	const limit = agents.MaxAndroidInstallerFileSize
	if r.ContentLength > limit {
		fail(w, http.StatusRequestEntityTooLarge, "单个文件不能超过 256 MiB。")
		return
	}
	_ = http.NewResponseController(w).SetReadDeadline(time.Now().Add(5 * time.Minute))
	body := http.MaxBytesReader(w, r.Body, limit)
	defer body.Close()
	file, err := s.agents.SaveAndroidInstallerFile(r.PathValue("name"), body)
	var sizeError *http.MaxBytesError
	switch {
	case errors.As(err, &sizeError):
		fail(w, http.StatusRequestEntityTooLarge, "单个文件不能超过 256 MiB。")
	case errors.Is(err, agents.ErrInvalid):
		fail(w, http.StatusBadRequest, "文件内容与 Android 安装包类型不匹配。")
	case err != nil:
		agentError(w, r, err)
	default:
		writeJSON(w, http.StatusCreated, file)
	}
}

func (s *Server) downloadAndroidInstallerFile(w http.ResponseWriter, r *http.Request) {
	serve := func(w http.ResponseWriter, r *http.Request, _ auth.Session, _ string) {
		name := r.PathValue("name")
		file, info, err := s.agents.OpenAndroidInstallerFile(name)
		if err != nil {
			agentError(w, r, err)
			return
		}
		defer file.Close()
		types := map[string]string{
			"GhostHand.apk":        "application/vnd.android.package-archive",
			"ghosthand-module.zip": "application/zip",
		}
		mediaType := types[name]
		if mediaType == "" {
			mediaType = "application/octet-stream"
		}
		w.Header().Set("Content-Type", mediaType)
		w.Header().Set("Content-Disposition", fmt.Sprintf(`attachment; filename=%q`, name))
		http.ServeContent(w, r, name, info.ModTime(), file)
	}
	if key := bearer(r); key != "" {
		expected := s.agents.NodeKey()
		if !windowsInstallOriginAllowed(requestOrigin(r)) ||
			(subtle.ConstantTimeCompare([]byte(key), []byte(expected)) != 1 &&
				subtle.ConstantTimeCompare([]byte(key), []byte(base64.StdEncoding.EncodeToString([]byte(expected)))) != 1) {
			fail(w, http.StatusUnauthorized, "请通过 HTTPS 使用有效的设备接入密钥下载。")
			return
		}
		serve(w, r, auth.Session{}, "")
		return
	}
	s.require(serve)(w, r)
}
