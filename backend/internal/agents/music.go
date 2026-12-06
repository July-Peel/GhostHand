package agents

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"strconv"
	"time"

	"ghosthand/backend/internal/music"
	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

func (s *Service) CanVerifyMusic(device string) bool {
	s.connectionMu.Lock()
	defer s.connectionMu.Unlock()
	p := s.connections[device]
	return p != nil && p.musicVerifyRequests != nil
}

func (s *Service) verifyMusicOnDevice(ctx context.Context, device, script string, options music.VerifyInput) (musicsource.Report, error) {
	s.connectionMu.Lock()
	p := s.connections[device]
	s.connectionMu.Unlock()
	if p == nil || p.musicVerifyRequests == nil {
		return musicsource.Report{}, errors.New("所选节点已离线或需要升级 Core")
	}
	if len(script) > p.musicVerifyMaxSize {
		return musicsource.Report{}, fmt.Errorf("所选节点最多验证 %d KiB 的脚本，请升级节点 Core 或改用服务端验证", p.musicVerifyMaxSize>>10)
	}
	id, err := proto.NewID()
	if err != nil {
		return musicsource.Report{}, err
	}
	reply := make(chan proto.MusicSourceVerifyReply, 1)
	p.musicVerifyPending.Store(id, reply)
	defer p.musicVerifyPending.Delete(id)
	req := proto.MusicSourceVerifyPayload{ID: id, Script: script, Platforms: options.Platforms, CheckLossless: options.CheckLossless}
	select {
	case p.musicVerifyRequests <- req:
	case <-p.desktopDone:
		return musicsource.Report{}, errors.New("验证节点已断开")
	case <-ctx.Done():
		return musicsource.Report{}, ctx.Err()
	}
	select {
	case result := <-reply:
		if result.Error != "" {
			return musicsource.Report{}, errors.New(result.Error)
		}
		var report musicsource.Report
		if err := json.Unmarshal(result.Report, &report); err != nil {
			return musicsource.Report{}, errors.New("节点返回的验证报告无效")
		}
		switch report.Status {
		case "verified", "partial", "deprecated", "failed":
			return report, nil
		default:
			return musicsource.Report{}, errors.New("节点返回的验证状态无效")
		}
	case <-p.desktopDone:
		return musicsource.Report{}, errors.New("验证节点已断开")
	case <-ctx.Done():
		return musicsource.Report{}, ctx.Err()
	}
}

func (s *Service) AudioService() *music.Service { return s.audio }
func (s *Service) AudioOnline(device string) bool {
	s.connectionMu.Lock()
	defer s.connectionMu.Unlock()
	p := s.connections[device]
	return p != nil && p.audioWake != nil
}
func (s *Service) WakeAudio(device string, tts bool) {
	s.connectionMu.Lock()
	p := s.connections[device]
	s.connectionMu.Unlock()
	if p == nil || p.audioWake == nil {
		return
	}
	wake := p.audioWake
	if tts {
		wake = p.ttsWake
	}
	select {
	case wake <- struct{}{}:
	default:
	}
}
func (s *Service) audioSignature(device, id, hash, operation, nonce, expires string) string {
	mac := hmac.New(sha256.New, s.key.Seed())
	fmt.Fprintf(mac, "music-source-v2\n%s\n%s\n%s\n%s\n%s\n%s", device, id, hash, operation, nonce, expires)
	return hex.EncodeToString(mac.Sum(nil))
}
func (s *Service) AudioPeer(ctx context.Context, device, token string) error {
	_, _, err := authenticate(ctx, s.store, device, token)
	return err
}
func (s *Service) AudioScript(ctx context.Context, device, token, id, hash, operation, nonce, expires, signature string) (string, error) {
	if _, _, err := authenticate(ctx, s.store, device, token); err != nil {
		return "", err
	}
	exp, err := strconv.ParseInt(expires, 10, 64)
	if err != nil || exp <= time.Now().Unix() || !hmac.Equal([]byte(signature), []byte(s.audioSignature(device, id, hash, operation, nonce, expires))) {
		return "", ErrDenied
	}
	desired, err := music.Desired(ctx, s.store, device)
	if err != nil {
		return "", err
	}
	if desired.OperationID != operation {
		return "", ErrDenied
	}
	for _, item := range desired.Sources {
		if item.ID == id && item.SHA256 == hash {
			if _, claimed := s.audioScriptTickets.LoadAndDelete(nonce); !claimed {
				return "", ErrDenied
			}
			return item.Script, nil
		}
	}
	return "", ErrDenied
}
func (s *Service) sendMusic(ctx context.Context, p *peer, ack uint64, force bool) error {
	desired, err := music.Desired(ctx, s.store, p.id)
	if err != nil {
		return err
	}
	if desired.BundleHash == p.musicHash && !force {
		var state string
		_ = s.store.QueryRowContext(ctx, `SELECT sync_state FROM device_music_sync_state WHERE device_id=?`, p.id).Scan(&state)
		if state != "pushing" && state != "pending_offline" {
			return nil
		}
	}
	if desired.OperationID != "" && desired.OperationID == p.musicOperation {
		return nil
	}
	size := 0
	for _, item := range desired.Sources {
		size += len(item.Script)
	}
	if size > 1<<20 {
		deadline := time.Now().Add(10 * time.Minute)
		expires := strconv.FormatInt(deadline.Unix(), 10)
		for i, item := range desired.Sources {
			nonce, err := proto.NewToken()
			if err != nil {
				return err
			}
			s.audioScriptTickets.Store(nonce, struct{}{})
			time.AfterFunc(time.Until(deadline), func() { s.audioScriptTickets.Delete(nonce) })
			signature := s.audioSignature(p.id, item.ID, item.SHA256, desired.OperationID, nonce, expires)
			q := url.Values{"sha256": {item.SHA256}, "operation": {desired.OperationID}, "nonce": {nonce}, "expires": {expires}, "signature": {signature}}
			desired.Sources[i].Script = ""
			desired.Sources[i].FetchURL = "/api/agent/music/sources/" + url.PathEscape(item.ID) + "?" + q.Encode()
		}
	}
	if desired.OperationID != "" {
		err := s.store.Write(ctx, func(tx *sql.Tx) error {
			now := time.Now().UnixMilli()
			_, err := tx.ExecContext(ctx, "UPDATE device_music_sync_state SET sync_state='pushing',pushed_at=?,updated_at=? WHERE device_id=? AND last_operation_id=?", now, now, p.id, desired.OperationID)
			return err
		})
		if err != nil {
			return err
		}
	}
	if err := sendFrame(ctx, p.conn, proto.MusicSourceSync, desired, ack); err != nil {
		return err
	}
	p.musicOperation, p.musicHash = desired.OperationID, desired.BundleHash
	return nil
}
func (s *Service) sendTTS(ctx context.Context, p *peer, ack uint64) error {
	config, _, err := music.EffectiveTTS(ctx, s.store, p.id)
	if err != nil {
		return err
	}
	if config.ConfigSHA256 == p.ttsHash {
		var applied, lastError string
		_ = s.store.QueryRowContext(ctx, `SELECT config_sha256,error FROM device_tts_sync_state WHERE device_id=?`, p.id).Scan(&applied, &lastError)
		if applied == config.ConfigSHA256 && lastError == "" {
			return nil
		}
	}
	if err := sendFrame(ctx, p.conn, proto.TTSConfigSync, config, ack); err != nil {
		return err
	}
	p.ttsHash = config.ConfigSHA256
	return nil
}
