package music

import (
	"cmp"
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"slices"
	"time"

	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

type query interface {
	QueryContext(context.Context, string, ...any) (*sql.Rows, error)
	QueryRowContext(context.Context, string, ...any) *sql.Row
}

type DesiredSource struct {
	ID       string `json:"id"`
	Name     string `json:"name"`
	Version  string `json:"version,omitempty"`
	Priority int    `json:"priority"`
	SHA256   string `json:"sha256"`
}

type Device struct {
	ID          string          `json:"device_id"`
	Name        string          `json:"device_name"`
	Platform    string          `json:"platform"`
	Connection  string          `json:"conn_state"`
	VerifyReady bool            `json:"verify_ready,omitempty"`
	DesiredHash string          `json:"desired_bundle_hash"`
	AppliedHash string          `json:"applied_bundle_hash"`
	State       string          `json:"sync_state"`
	Operation   string          `json:"operation_id"`
	Detail      string          `json:"detail"`
	Loaded      json.RawMessage `json:"loaded_sources"`
	Desired     []DesiredSource `json:"desired_sources"`
	AppliedAt   *int64          `json:"applied_at"`
}
type PushInput struct {
	Devices []string `json:"device_ids"`
	All     bool     `json:"all_devices"`
	Sources []string `json:"source_ids"`
	Mode    string   `json:"mode"`
	Offline *bool    `json:"sync_offline"`
	Force   bool     `json:"force"`
}

const deviceStateQuery = `SELECT d.id,d.name,d.platform,d.conn_state,COALESCE(m.desired_bundle_hash,''),COALESCE(m.applied_bundle_hash,''),
 COALESCE(m.sync_state,'idle'),COALESCE(m.last_operation_id,''),COALESCE(m.last_sync_detail,''),COALESCE(m.loaded_sources_json,'[]'),
 COALESCE(m.desired_sources_json,'[]'),m.applied_at FROM devices d LEFT JOIN device_music_sync_state m ON m.device_id=d.id
 WHERE d.is_demo=0 AND d.platform IN ('windows','android')`

func scanDevice(row interface{ Scan(...any) error }) (Device, error) {
	var d Device
	var loaded string
	var desired []byte
	if err := row.Scan(&d.ID, &d.Name, &d.Platform, &d.Connection, &d.DesiredHash, &d.AppliedHash, &d.State,
		&d.Operation, &d.Detail, &loaded, &desired, &d.AppliedAt); err != nil {
		return Device{}, err
	}
	d.Loaded = json.RawMessage(loaded)
	if err := json.Unmarshal(desired, &d.Desired); err != nil {
		return Device{}, err
	}
	if d.Desired == nil {
		d.Desired = []DesiredSource{}
	}
	return d, nil
}

func deviceState(ctx context.Context, q query, deviceID string) (Device, error) {
	return scanDevice(q.QueryRowContext(ctx, deviceStateQuery+` AND d.id=?`, deviceID))
}

func Devices(ctx context.Context, q query, platform string) ([]Device, error) {
	rows, err := q.QueryContext(ctx, deviceStateQuery+` AND (?='' OR d.platform=?) ORDER BY d.name,d.id`, platform, platform)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	devices := []Device{}
	for rows.Next() {
		d, err := scanDevice(rows)
		if err != nil {
			return nil, err
		}
		devices = append(devices, d)
	}
	return devices, rows.Err()
}
func Desired(ctx context.Context, q query, device string) (proto.MusicSourceSyncPayload, error) {
	p := proto.MusicSourceSyncPayload{Sources: []proto.MusicSourceItem{}}
	var raw string
	err := q.QueryRowContext(ctx, `SELECT last_operation_id,desired_bundle_hash,desired_sources_json FROM device_music_sync_state WHERE device_id=?`, device).Scan(&p.OperationID, &p.BundleHash, &raw)
	if err == sql.ErrNoRows {
		return p, nil
	}
	if err == nil {
		err = json.Unmarshal([]byte(raw), &p.Sources)
		sortSources(p.Sources)
	}
	return p, err
}
func sortSources(items []proto.MusicSourceItem) {
	slices.SortFunc(items, func(a, b proto.MusicSourceItem) int {
		return cmp.Or(cmp.Compare(a.Priority, b.Priority), cmp.Compare(a.ID, b.ID))
	})
}

func SetDesired(ctx context.Context, tx *sql.Tx, device string, items []proto.MusicSourceItem, state string) (proto.MusicSourceSyncPayload, error) {
	id, err := proto.NewID()
	if err != nil {
		return proto.MusicSourceSyncPayload{}, err
	}
	items = slices.Clone(items)
	if items == nil {
		items = []proto.MusicSourceItem{}
	}
	for i := range items {
		if err := loadPlatformHints(ctx, tx, &items[i]); err != nil {
			return proto.MusicSourceSyncPayload{}, err
		}
	}
	sortSources(items)
	p := proto.MusicSourceSyncPayload{OperationID: id, BundleHash: proto.MusicBundleHash(items), Sources: items}
	raw, err := json.Marshal(items)
	if err != nil {
		return p, err
	}
	now := time.Now().UnixMilli()
	_, err = tx.ExecContext(ctx, `INSERT INTO device_music_sync_state(device_id,desired_bundle_hash,desired_sources_json,sync_state,last_operation_id,updated_at)
 VALUES(?,?,?,?,?,?) ON CONFLICT(device_id) DO UPDATE SET desired_bundle_hash=excluded.desired_bundle_hash,
 desired_sources_json=excluded.desired_sources_json,sync_state=excluded.sync_state,last_operation_id=excluded.last_operation_id,last_sync_detail='',updated_at=excluded.updated_at`,
		device, p.BundleHash, string(raw), state, id, now)
	if err != nil {
		return p, err
	}
	return p, RecordEvent(ctx, tx, device, "music.device.sync", map[string]any{"device_id": device, "operation_id": id, "sync_state": state, "desired_bundle_hash": p.BundleHash})
}

func loadPlatformHints(ctx context.Context, tx *sql.Tx, item *proto.MusicSourceItem) error {
	var detail string
	err := tx.QueryRowContext(ctx, `SELECT verify_detail_json FROM music_sources WHERE id=? AND script_sha256=?`, item.ID, item.SHA256).Scan(&detail)
	if err == sql.ErrNoRows {
		return nil
	}
	if err != nil {
		return err
	}
	var report musicsource.Report
	if json.Unmarshal([]byte(detail), &report) != nil || len(report.Platforms) == 0 {
		return nil
	}
	item.VerifiedPlatforms, item.FailedPlatforms = nil, nil
	for platform, result := range report.Platforms {
		switch {
		case result.Skipped:
		case result.OK && (result.CatalogOK == nil || *result.CatalogOK):
			item.VerifiedPlatforms = append(item.VerifiedPlatforms, platform)
		case !result.OK:
			item.FailedPlatforms = append(item.FailedPlatforms, platform)
		}
	}
	slices.Sort(item.VerifiedPlatforms)
	slices.Sort(item.FailedPlatforms)
	return nil
}

func (s *Service) Push(ctx context.Context, user int64, in PushInput, online func(string) bool) ([]Device, error) {
	if in.Mode == "" {
		in.Mode = "replace"
	}
	if in.Mode != "replace" && in.Mode != "merge" && in.Mode != "clear" && in.Mode != "remove" ||
		!in.All && len(in.Devices) == 0 || len(in.Sources) > proto.MaxMusicSources {
		return nil, ErrInput
	}
	if in.Mode == "remove" && (len(in.Sources) == 0 || slices.Contains(in.Sources, "")) {
		return nil, ErrInput
	}
	if in.Mode == "clear" {
		in.Sources = nil
	}
	snapshot, err := Devices(ctx, s.Store, "")
	if err != nil {
		return nil, err
	}
	ready := make(map[string]bool, len(snapshot))
	for _, device := range snapshot {
		if in.All || slices.Contains(in.Devices, device.ID) {
			ready[device.ID] = online(device.ID)
		}
	}
	out := []Device{}
	err = s.Store.Write(ctx, func(tx *sql.Tx) error {
		all, err := Devices(ctx, tx, "")
		if err != nil {
			return err
		}
		selected := []Device{}
		for _, d := range all {
			if in.All || slices.Contains(in.Devices, d.ID) {
				selected = append(selected, d)
			}
		}
		if !in.All {
			for _, id := range in.Devices {
				if !slices.ContainsFunc(selected, func(d Device) bool { return d.ID == id }) {
					return fmt.Errorf("%w: unknown audio device %s", ErrInput, id)
				}
			}
		}
		sources := []proto.MusicSourceItem{}
		var pushSourceIDs []string
		if in.Mode != "remove" {
			pushSourceIDs = in.Sources
		}
		for _, id := range pushSourceIDs {
			if slices.ContainsFunc(sources, func(item proto.MusicSourceItem) bool { return item.ID == id }) {
				continue
			}
			var item proto.MusicSourceItem
			var enabled bool
			var status string
			err := tx.QueryRowContext(ctx, `SELECT id,name,version,priority,script_sha256,script_content,enabled,verify_status FROM music_sources WHERE id=?`, id).
				Scan(&item.ID, &item.Name, &item.Version, &item.Priority, &item.SHA256, &item.Script, &enabled, &status)
			if err != nil {
				return err
			}
			if !enabled || ((status != "verified" && status != "partial") && !in.Force) {
				return fmt.Errorf("%w: source %s is %s", ErrInput, item.Name, status)
			}
			sources = append(sources, item)
		}
		for _, d := range selected {
			state := "pending_offline"
			if ready[d.ID] {
				state = "pushing"
			} else if in.Offline != nil && !*in.Offline {
				d.State = "skipped_offline"
				out = append(out, d)
				continue
			}
			if in.Mode == "remove" {
				updated, err := removeDeviceSources(ctx, tx, d, in.Sources, state)
				if err == sql.ErrNoRows {
					continue
				}
				if err != nil {
					return err
				}
				out = append(out, updated)
				continue
			}
			items := slices.Clone(sources)
			if in.Mode == "merge" {
				old, err := Desired(ctx, tx, d.ID)
				if err != nil {
					return err
				}
				for _, item := range old.Sources {
					if slices.ContainsFunc(items, func(e proto.MusicSourceItem) bool { return e.ID == item.ID }) {
						continue
					}
					var exists bool
					if err := tx.QueryRowContext(ctx, "SELECT EXISTS(SELECT 1 FROM music_sources WHERE id=?)", item.ID).Scan(&exists); err != nil {
						return err
					}
					if exists {
						items = append(items, item)
					}
				}
			}
			if len(items) > proto.MaxMusicSources {
				return fmt.Errorf("%w: at most %d sources per device", ErrInput, proto.MaxMusicSources)
			}
			if _, err := tx.ExecContext(ctx, `DELETE FROM device_music_sources WHERE device_id=?`, d.ID); err != nil {
				return err
			}
			for _, item := range items {
				if _, err := tx.ExecContext(ctx, `INSERT INTO device_music_sources(device_id,source_id,priority,assigned_by,assigned_at)
     SELECT ?,id,?,?,? FROM music_sources WHERE id=?`, d.ID, item.Priority, user, time.Now().UnixMilli(), item.ID); err != nil {
					return err
				}
			}
			if _, err := SetDesired(ctx, tx, d.ID, items, state); err != nil {
				return err
			}
			updated, err := deviceState(ctx, tx, d.ID)
			if err != nil {
				return err
			}
			out = append(out, updated)
		}
		return nil
	})
	return out, err
}
func (s *Service) Resync(ctx context.Context, device string, online bool) error {
	return s.Store.Write(ctx, func(tx *sql.Tx) error {
		var exists bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM devices WHERE id=? AND is_demo=0 AND platform IN('windows','android'))`, device).Scan(&exists); err != nil {
			return err
		}
		if !exists {
			return sql.ErrNoRows
		}
		p, err := Desired(ctx, tx, device)
		if err != nil {
			return err
		}
		state := "pending_offline"
		if online {
			state = "pushing"
		}
		_, err = SetDesired(ctx, tx, device, p.Sources, state)
		return err
	})
}

func (s *Service) RemoveDeviceSource(ctx context.Context, deviceID, sourceID string, online bool) (Device, bool, error) {
	if deviceID == "" || sourceID == "" {
		return Device{}, false, ErrInput
	}
	state := "pending_offline"
	if online {
		state = "pushing"
	}
	var updated Device
	err := s.Store.Write(ctx, func(tx *sql.Tx) error {
		d, err := deviceState(ctx, tx, deviceID)
		if err != nil {
			return err
		}
		updated, err = removeDeviceSources(ctx, tx, d, []string{sourceID}, state)
		return err
	})
	if err != nil {
		return Device{}, false, err
	}
	return updated, online, nil
}

func removeDeviceSources(ctx context.Context, tx *sql.Tx, d Device, sourceIDs []string, state string) (Device, error) {
	desired, err := Desired(ctx, tx, d.ID)
	if err != nil {
		return Device{}, err
	}
	remaining := slices.DeleteFunc(desired.Sources, func(item proto.MusicSourceItem) bool {
		return slices.Contains(sourceIDs, item.ID)
	})
	removed := len(remaining) != len(desired.Sources)
	for _, id := range sourceIDs {
		result, err := tx.ExecContext(ctx, `DELETE FROM device_music_sources WHERE device_id=? AND source_id=?`, d.ID, id)
		if err != nil {
			return Device{}, err
		}
		count, err := result.RowsAffected()
		if err != nil {
			return Device{}, err
		}
		removed = removed || count > 0
	}
	if !removed {
		var loaded []proto.LoadedMusicSourceStatus
		if err := json.Unmarshal(d.Loaded, &loaded); err != nil {
			return Device{}, err
		}
		if !slices.ContainsFunc(loaded, func(item proto.LoadedMusicSourceStatus) bool {
			return slices.Contains(sourceIDs, item.ID)
		}) {
			return Device{}, sql.ErrNoRows
		}
		if d.State == "pushing" {
			return d, nil
		}
	}
	if _, err := SetDesired(ctx, tx, d.ID, remaining, state); err != nil {
		return Device{}, err
	}
	return deviceState(ctx, tx, d.ID)
}

func ApplyMusicResult(ctx context.Context, tx *sql.Tx, device string, p proto.MusicSourceSyncResultPayload) error {
	if p.State != "synced" && p.State != "partial" && p.State != "failed" || len(p.LoadedSources) > proto.MaxMusicSources {
		return ErrInput
	}
	desired, err := Desired(ctx, tx, device)
	if err != nil {
		return err
	}
	if desired.OperationID != "" && desired.OperationID != p.OperationID {
		return nil
	}
	if p.State != "failed" && desired.BundleHash != p.AppliedBundleHash {
		return ErrInput
	}
	raw, err := json.Marshal(p.LoadedSources)
	if err != nil {
		return err
	}
	now := time.Now().UnixMilli()
	var loaded string
	var appliedAt *int64
	err = tx.QueryRowContext(ctx, `UPDATE device_music_sync_state SET
 applied_bundle_hash=?,sync_state=?,last_sync_detail=?,updated_at=?,
 loaded_sources_json=CASE WHEN ?='failed' AND applied_bundle_hash=? THEN loaded_sources_json ELSE ? END,
 applied_at=CASE WHEN ?='failed' AND applied_bundle_hash=? THEN applied_at ELSE NULLIF(?,0) END
 WHERE device_id=? AND last_operation_id=? RETURNING loaded_sources_json,applied_at`,
		p.AppliedBundleHash, p.State, p.Detail, now, p.State, p.AppliedBundleHash, string(raw),
		p.State, p.AppliedBundleHash, p.AppliedAt, device, p.OperationID).Scan(&loaded, &appliedAt)
	if err == sql.ErrNoRows {
		return nil
	}
	if err != nil {
		return err
	}
	return RecordEvent(ctx, tx, device, "music.device.sync", map[string]any{"device_id": device, "operation_id": p.OperationID, "sync_state": p.State, "applied_bundle_hash": p.AppliedBundleHash, "loaded_sources": json.RawMessage(loaded), "detail": p.Detail, "applied_at": appliedAt})
}
