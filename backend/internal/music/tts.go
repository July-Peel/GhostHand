package music

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"time"

	"ghosthand/proto"
	"ghosthand/proto/edgetts"
)

type TTSInput struct {
	Inherit  bool    `json:"inherit_global"`
	Push     *bool   `json:"push_online_devices"`
	Provider *string `json:"provider,omitempty"`
	Voice    *string `json:"voice,omitempty"`
	Rate     *string `json:"rate,omitempty"`
	Pitch    *string `json:"pitch,omitempty"`
	Volume   *int    `json:"volume_pct,omitempty"`
	Policy   *string `json:"music_policy,omitempty"`
	Marquee  *string `json:"marquee_mode,omitempty"`
	Endpoint *string `json:"edge_endpoint,omitempty"`
	Token    *string `json:"edge_client_token,omitempty"`
	Chromium *string `json:"edge_chromium_ver,omitempty"`
	GEC      *string `json:"edge_sec_gec_ver,omitempty"`
	Proxy    *string `json:"proxy_url,omitempty"`
}

func (in TTSInput) Apply(c *proto.TTSConfigSyncPayload) {
	for _, pair := range [][2]*string{{in.Provider, &c.Provider}, {in.Voice, &c.Voice}, {in.Rate, &c.Rate}, {in.Pitch, &c.Pitch}, {in.Policy, &c.MusicPolicy}, {in.Marquee, &c.MarqueeMode}, {in.Endpoint, &c.EdgeEndpoint}, {in.Token, &c.EdgeClientToken}, {in.Chromium, &c.EdgeChromiumVer}, {in.GEC, &c.EdgeSecGECVer}, {in.Proxy, &c.ProxyURL}} {
		if pair[0] != nil {
			*pair[1] = *pair[0]
		}
	}
	if in.Volume != nil {
		c.VolumePct = *in.Volume
	}
	c.Voice = edgetts.VoiceID(c.Voice)
	c.ConfigSHA256 = c.Hash()
}
func readOverride(ctx context.Context, q query, scope string) (TTSInput, bool, error) {
	var raw string
	err := q.QueryRowContext(ctx, `SELECT overrides_json FROM tts_configs WHERE scope=?`, scope).Scan(&raw)
	if err == sql.ErrNoRows {
		return TTSInput{}, false, nil
	}
	var input TTSInput
	if err == nil {
		err = json.Unmarshal([]byte(raw), &input)
	}
	return input, true, err
}
func EffectiveTTS(ctx context.Context, q query, device string) (proto.TTSConfigSyncPayload, bool, error) {
	c := edgetts.Defaults()
	in, _, err := readOverride(ctx, q, "global")
	if err != nil {
		return c, false, err
	}
	in.Apply(&c)
	if device == "" {
		return c, false, nil
	}
	in, overridden, err := readOverride(ctx, q, "device:"+device)
	if err == nil && overridden {
		in.Apply(&c)
	}
	return c, overridden, err
}
func (s *Service) SetTTS(ctx context.Context, device string, user int64, in TTSInput) (proto.TTSConfigSyncPayload, error) {
	var cfg proto.TTSConfigSyncPayload
	err := s.Store.Write(ctx, func(tx *sql.Tx) error {
		scope := "global"
		if device != "" {
			var exists bool
			if err := tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM devices WHERE id=? AND is_demo=0 AND platform IN('windows','android'))`, device).Scan(&exists); err != nil {
				return err
			}
			if !exists {
				return sql.ErrNoRows
			}
			scope = "device:" + device
			if in.Inherit {
				if _, err := tx.ExecContext(ctx, `DELETE FROM tts_configs WHERE scope=?`, scope); err != nil {
					return err
				}
				var err error
				cfg, _, err = EffectiveTTS(ctx, tx, device)
				return err
			}
			fields := in
			fields.Push = nil
			if fields == (TTSInput{}) {
				var err error
				cfg, _, err = EffectiveTTS(ctx, tx, device)
				return err
			}
		}
		current, _, err := readOverride(ctx, tx, scope)
		if err != nil {
			return err
		}
		data, _ := json.Marshal(in)
		if err := json.Unmarshal(data, &current); err != nil {
			return err
		}
		current.Inherit, current.Push = false, nil
		cfg, _, err = EffectiveTTS(ctx, tx, "")
		if err != nil {
			return err
		}
		if device == "" {
			cfg = edgetts.Defaults()
		}
		current.Apply(&cfg)
		if err := edgetts.ValidateConfig(cfg); err != nil {
			return fmt.Errorf("%w: %v", ErrInput, err)
		}
		data, _ = json.Marshal(current)
		now := time.Now().UnixMilli()
		_, err = tx.ExecContext(ctx, `INSERT INTO tts_configs(scope,overrides_json,provider,voice,rate,pitch,volume_pct,music_policy,marquee_mode,
   edge_endpoint,edge_client_token,edge_chromium_ver,edge_sec_gec_ver,proxy_url,config_sha256,updated_by,updated_at)
   VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(scope) DO UPDATE SET overrides_json=excluded.overrides_json,provider=excluded.provider,voice=excluded.voice,
   rate=excluded.rate,pitch=excluded.pitch,volume_pct=excluded.volume_pct,music_policy=excluded.music_policy,marquee_mode=excluded.marquee_mode,
   edge_endpoint=excluded.edge_endpoint,edge_client_token=excluded.edge_client_token,edge_chromium_ver=excluded.edge_chromium_ver,edge_sec_gec_ver=excluded.edge_sec_gec_ver,
   proxy_url=excluded.proxy_url,config_sha256=excluded.config_sha256,updated_by=excluded.updated_by,updated_at=excluded.updated_at`,
			scope, string(data), cfg.Provider, cfg.Voice, cfg.Rate, cfg.Pitch, cfg.VolumePct, cfg.MusicPolicy, cfg.MarqueeMode, cfg.EdgeEndpoint, cfg.EdgeClientToken, cfg.EdgeChromiumVer, cfg.EdgeSecGECVer, cfg.ProxyURL, cfg.ConfigSHA256, user, now)
		if err != nil || device != "" {
			return err
		}
		devices, err := Devices(ctx, tx, "")
		if err != nil {
			return err
		}
		for _, d := range devices {
			effective, _, err := EffectiveTTS(ctx, tx, d.ID)
			if err != nil {
				return err
			}
			if err := edgetts.ValidateConfig(effective); err != nil {
				return fmt.Errorf("%w: %s: %v", ErrInput, d.Name, err)
			}
		}
		return nil
	})
	return cfg, err
}
func ApplyTTSResult(ctx context.Context, tx *sql.Tx, device string, p proto.TTSSyncResult) error {
	cfg, _, err := EffectiveTTS(ctx, tx, device)
	if err != nil || cfg.ConfigSHA256 != p.ConfigSHA256 {
		return err
	}
	now := time.Now().UnixMilli()
	_, err = tx.ExecContext(ctx, `INSERT INTO device_tts_sync_state(device_id,config_sha256,error,synced_at) VALUES(?,?,?,?)
 ON CONFLICT(device_id) DO UPDATE SET config_sha256=excluded.config_sha256,error=excluded.error,synced_at=excluded.synced_at`, device, p.ConfigSHA256, p.Error, now)
	if err != nil {
		return err
	}
	return RecordEvent(ctx, tx, device, "tts.device.sync", map[string]any{"device_id": device, "voice": cfg.Voice, "rate": cfg.Rate, "pitch": cfg.Pitch, "config_sha256": p.ConfigSHA256, "synced_at": now, "error": p.Error})
}
