package music

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"maps"
	"net/http"
	"slices"
	"strings"
	"sync"
	"time"

	"ghosthand/backend/internal/db"
	"ghosthand/proto"
	"ghosthand/proto/musicsource"
)

type Service struct {
	Store          *db.Store
	Context        context.Context
	Network        musicsource.Network
	slots          chan struct{}
	verifyMu       sync.Mutex
	deviceSlots    map[string]*deviceVerifySlot
	VerifyOnDevice func(context.Context, string, string, VerifyInput) (musicsource.Report, error)
}

type deviceVerifySlot struct {
	active chan struct{}
	users  int
}

var ErrInput = errors.New("invalid audio request")
var ErrConflict = errors.New("audio configuration changed or script already exists")

func New(ctx context.Context, store *db.Store) *Service {
	return &Service{Store: store, Context: ctx, slots: make(chan struct{}, 2), Network: musicsource.NetworkFromEnvironment()}
}

type Source struct {
	ID string `json:"id"`
	musicsource.Metadata
	ImportURL   string          `json:"import_url"`
	Script      string          `json:"script_content,omitempty"`
	SHA         string          `json:"script_sha256"`
	Size        int             `json:"script_size"`
	Priority    int             `json:"priority"`
	Enabled     bool            `json:"enabled"`
	Status      string          `json:"verify_status"`
	VerifyError string          `json:"verify_error,omitempty"`
	Summary     string          `json:"verify_summary"`
	Detail      json.RawMessage `json:"verify_detail,omitempty"`
	Caps        json.RawMessage `json:"declared_caps"`
	VerifiedAt  *int64          `json:"verified_at"`
	CreatedBy   int64           `json:"created_by"`
	CreatedAt   int64           `json:"created_at"`
	UpdatedAt   int64           `json:"updated_at"`
	Bound       int             `json:"bound_devices"`
}
type SourceInput struct {
	Mode         string  `json:"mode"`
	Script       *string `json:"script"`
	ImportURL    string  `json:"import_url"`
	Name         *string `json:"name"`
	Priority     *int    `json:"priority"`
	Enabled      *bool   `json:"enabled"`
	Refetch      bool    `json:"refetch_url"`
	AutoVerify   *bool   `json:"auto_verify"`
	VerifyDevice string  `json:"verify_device_id,omitempty"`
}
type VerifyInput struct {
	Platforms     []string `json:"platforms"`
	CheckLossless bool     `json:"check_lossless"`
	DeviceID      string   `json:"device_id,omitempty"`
}
type verificationRequest struct {
	Options VerifyInput `json:"request"`
}

func validationDetail(options VerifyInput) string {
	data, _ := json.Marshal(verificationRequest{Options: options})
	return string(data)
}

const columns = `s.id,s.name,s.description,s.version,s.author,s.homepage,s.repository,s.update_url,s.import_url,s.script_sha256,s.script_size,
s.priority,s.enabled,s.verify_status,s.verify_summary,s.declared_caps_json,s.verified_at,s.created_by,s.created_at,s.updated_at,
(SELECT COUNT(*) FROM device_music_sources WHERE source_id=s.id AND enabled=1)`

func scanSource(row interface{ Scan(...any) error }, full bool) (Source, error) {
	var s Source
	var caps, detail string
	args := []any{&s.ID, &s.Name, &s.Description, &s.Version, &s.Author, &s.Homepage, &s.Repository, &s.UpdateURL, &s.ImportURL, &s.SHA, &s.Size, &s.Priority, &s.Enabled, &s.Status, &s.Summary, &caps, &s.VerifiedAt, &s.CreatedBy, &s.CreatedAt, &s.UpdatedAt, &s.Bound}
	if full {
		args = append(args, &s.Script)
	}
	args = append(args, &detail)
	err := row.Scan(args...)
	s.Caps = json.RawMessage(caps)
	if full {
		s.Detail = json.RawMessage(detail)
	}
	if s.Status == "failed" || s.Status == "partial" || s.Status == "deprecated" {
		var report musicsource.Report
		if json.Unmarshal([]byte(detail), &report) == nil {
			s.VerifyError = verificationError(report)
		}
		if s.VerifyError == "" && s.Status == "failed" {
			s.VerifyError = s.Summary
		}
	}
	return s, err
}

func verificationError(report musicsource.Report) string {
	for _, platform := range slices.Sorted(maps.Keys(report.Platforms)) {
		p := report.Platforms[platform]
		if p.Skipped {
			continue
		}
		if !p.OK && p.Error != "" {
			return platform + ": " + p.Error
		}
		if p.CatalogError != "" {
			return platform + " 目录搜索: " + p.CatalogError
		}
	}
	if report.Status == "deprecated" && report.UpdateAlert != nil {
		return report.UpdateAlert.Log
	}
	if report.Status == "failed" {
		return report.Summary
	}
	return ""
}
func (s *Service) List(ctx context.Context, enabled, status string) ([]Source, error) {
	if enabled != "" && enabled != "0" && enabled != "1" {
		return nil, ErrInput
	}
	rows, err := s.Store.QueryContext(ctx, `SELECT `+columns+`,CASE WHEN s.verify_status IN ('failed','partial','deprecated') THEN s.verify_detail_json ELSE '{}' END FROM music_sources s WHERE (?='' OR CAST(s.enabled AS TEXT)=?)
 AND (?='' OR s.verify_status=?) ORDER BY s.priority,s.updated_at DESC,s.id`, enabled, enabled, status, status)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	list := []Source{}
	for rows.Next() {
		source, err := scanSource(rows, false)
		if err != nil {
			return nil, err
		}
		list = append(list, source)
	}
	return list, rows.Err()
}
func (s *Service) Get(ctx context.Context, id string) (Source, error) {
	return scanSource(s.Store.QueryRowContext(ctx, `SELECT `+columns+`,s.script_content,s.verify_detail_json FROM music_sources s WHERE id=?`, id), true)
}
func (s *Service) fetch(ctx context.Context, address string) (string, error) {
	url, err := musicsource.HTTPURL(address)
	if err != nil {
		return "", fmt.Errorf("%w: %v", ErrInput, err)
	}
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, "GET", url.String(), nil)
	if err != nil {
		return "", err
	}
	response, err := s.Network.Client().Do(req)
	if err != nil {
		return "", fmt.Errorf("%w: fetch source: %v", ErrInput, err)
	}
	defer response.Body.Close()
	if response.StatusCode != 200 {
		return "", fmt.Errorf("%w: source HTTP %d", ErrInput, response.StatusCode)
	}
	const htmlMessage = "获取到的内容为网页而非 JS 脚本。若为 GitHub 链接，请使用 raw.githubusercontent.com 原始链接"
	if strings.Contains(strings.ToLower(response.Header.Get("Content-Type")), "text/html") {
		return "", fmt.Errorf("%w: %s", ErrInput, htmlMessage)
	}
	body, err := io.ReadAll(io.LimitReader(response.Body, proto.MaxMusicScript+1))
	if err != nil {
		return "", err
	}
	prefix := bytes.TrimSpace(bytes.TrimPrefix(body, []byte("\xef\xbb\xbf")))
	prefix = bytes.ToLower(prefix[:min(len(prefix), 16)])
	if bytes.HasPrefix(prefix, []byte("<!doctype html")) || bytes.HasPrefix(prefix, []byte("<html")) {
		return "", fmt.Errorf("%w: %s", ErrInput, htmlMessage)
	}
	return string(body), nil
}
func populate(source *Source, script string) error {
	if err := musicsource.CheckScript(script); err != nil {
		return fmt.Errorf("%w: %v", ErrInput, err)
	}
	source.Metadata = musicsource.ParseMetadata(script)
	if source.Homepage == "" {
		source.Homepage = source.ImportURL
	}
	source.Script, source.SHA, source.Size = script, proto.SHA256([]byte(script)), len(script)
	return nil
}
func applyInput(source *Source, in SourceInput) error {
	if in.Name != nil {
		source.Name = strings.TrimSpace(*in.Name)
	}
	if source.Name == "" {
		source.Name = "自定义音源"
	}
	if len(source.Name) > 512 {
		return ErrInput
	}
	if in.Priority != nil {
		source.Priority = *in.Priority
	}
	if source.Priority < -100000 || source.Priority > 100000 {
		return ErrInput
	}
	if in.Enabled != nil {
		source.Enabled = *in.Enabled
	}
	return nil
}
func (s *Service) Create(ctx context.Context, user int64, in SourceInput) (Source, error) {
	id, err := proto.NewID()
	if err != nil {
		return Source{}, err
	}
	source := Source{ID: "ms_" + id, ImportURL: strings.TrimSpace(in.ImportURL), Priority: 100, Enabled: true, Status: "pending", Caps: json.RawMessage("{}")}
	script := ""
	switch in.Mode {
	case "url":
		script, err = s.fetch(ctx, source.ImportURL)
	case "", "inline":
		if in.Script != nil {
			script = *in.Script
		}
	default:
		return Source{}, ErrInput
	}
	if err != nil {
		return Source{}, err
	}
	if err := populate(&source, script); err != nil {
		return Source{}, err
	}
	if err := applyInput(&source, in); err != nil {
		return Source{}, err
	}
	generation := ""
	if in.AutoVerify == nil || *in.AutoVerify {
		source.Status, generation = "running", id
	}
	now := time.Now().UnixMilli()
	options := VerifyInput{DeviceID: in.VerifyDevice}
	source.CreatedAt, source.UpdatedAt, source.CreatedBy = now, now, user
	err = s.Store.Write(ctx, func(tx *sql.Tx) error {
		result, err := tx.ExecContext(ctx, `INSERT INTO music_sources
   (id,name,description,version,author,homepage,repository,update_url,import_url,script_content,script_sha256,script_size,priority,enabled,verify_status,verify_generation,verify_detail_json,created_by,created_at,updated_at)
   VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(script_sha256) DO NOTHING`, source.ID, source.Name, source.Description, source.Version, source.Author, source.Homepage, source.Repository, source.UpdateURL, source.ImportURL, source.Script, source.SHA, source.Size, source.Priority, source.Enabled, source.Status, generation, validationDetail(options), user, now, now)
		return checkChanged(result, err)
	})
	if err == nil && generation != "" {
		s.validate(source, generation, options)
	}
	source.Script = ""
	return source, err
}
func checkChanged(result sql.Result, err error) error {
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err == nil && n == 0 {
		return ErrConflict
	}
	return err
}
func (s *Service) Update(ctx context.Context, id string, in SourceInput) (Source, []string, error) {
	source, err := s.Get(ctx, id)
	if err != nil {
		return Source{}, nil, err
	}
	previousSHA, previousUpdated := source.SHA, source.UpdatedAt
	script := source.Script
	if in.Refetch {
		script, err = s.fetch(ctx, source.ImportURL)
		if err != nil {
			return Source{}, nil, err
		}
	} else if in.Script != nil {
		script = *in.Script
	}
	changed := script != source.Script
	if changed {
		displayName := source.Name
		if err := populate(&source, script); err != nil {
			return Source{}, nil, err
		}
		source.Name = displayName
	}
	if err := applyInput(&source, in); err != nil {
		return Source{}, nil, err
	}
	now := max(time.Now().UnixMilli(), previousUpdated+1)
	generation := ""
	options := VerifyInput{DeviceID: in.VerifyDevice}
	if changed {
		source.Status, source.VerifyError, source.Summary = "pending", "", ""
		source.Detail, source.Caps, source.VerifiedAt = json.RawMessage("{}"), json.RawMessage("{}"), nil
		if in.AutoVerify == nil || *in.AutoVerify {
			generation, err = proto.NewID()
			if err != nil {
				return Source{}, nil, err
			}
			source.Status = "running"
		}
	}
	var devices []string
	err = s.Store.Write(ctx, func(tx *sql.Tx) error {
		var conflict bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM music_sources WHERE script_sha256=? AND id<>?)`, source.SHA, id).Scan(&conflict); err != nil {
			return err
		}
		if conflict {
			return ErrConflict
		}
		result, err := tx.ExecContext(ctx, `UPDATE music_sources SET name=?,description=?,version=?,author=?,homepage=?,repository=?,update_url=?,script_content=?,script_sha256=?,script_size=?,
  priority=?,enabled=?,updated_at=?, verify_status=CASE WHEN ? THEN ? ELSE verify_status END,
  verify_generation=CASE WHEN ? THEN ? ELSE verify_generation END, verify_summary=CASE WHEN ? THEN '' ELSE verify_summary END,
  verify_detail_json=CASE WHEN ? THEN ? ELSE verify_detail_json END, declared_caps_json=CASE WHEN ? THEN '{}' ELSE declared_caps_json END,
  verified_at=CASE WHEN ? THEN NULL ELSE verified_at END WHERE id=? AND script_sha256=? AND updated_at=?`,
			source.Name, source.Description, source.Version, source.Author, source.Homepage, source.Repository, source.UpdateURL, source.Script, source.SHA, source.Size, source.Priority, source.Enabled, now,
			changed, source.Status, changed, generation, changed, changed, validationDetail(options), changed, changed, id, previousSHA, previousUpdated)
		if err := checkChanged(result, err); err != nil {
			return err
		}
		devices, err = affected(ctx, tx, id)
		return err
	})
	if err == nil && generation != "" {
		s.validate(source, generation, options)
	}
	source.UpdatedAt = now
	source.Script = ""
	return source, devices, err
}
func affected(ctx context.Context, tx *sql.Tx, id string) ([]string, error) {
	rows, err := tx.QueryContext(ctx, `SELECT device_id FROM device_music_sources WHERE source_id=? AND enabled=1 ORDER BY device_id`, id)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var device string
		if err := rows.Scan(&device); err != nil {
			return nil, err
		}
		out = append(out, device)
	}
	return out, rows.Err()
}
func (s *Service) Delete(ctx context.Context, id string, syncDevices bool) ([]string, error) {
	var devices []string
	err := s.Store.Write(ctx, func(tx *sql.Tx) error {
		var err error
		devices, err = affected(ctx, tx, id)
		if err != nil {
			return err
		}
		result, err := tx.ExecContext(ctx, `DELETE FROM music_sources WHERE id=?`, id)
		if err != nil {
			return err
		}
		if n, _ := result.RowsAffected(); n == 0 {
			return sql.ErrNoRows
		}
		if syncDevices {
			for _, device := range devices {
				snapshot, err := Desired(ctx, tx, device)
				if err != nil {
					return err
				}
				items := snapshot.Sources[:0]
				for _, item := range snapshot.Sources {
					if item.ID != id {
						items = append(items, item)
					}
				}
				if _, err := SetDesired(ctx, tx, device, items, "pending_offline"); err != nil {
					return err
				}
			}
		}
		return nil
	})
	return devices, err
}
func (s *Service) Verify(ctx context.Context, id string, options VerifyInput) (<-chan musicsource.Report, error) {
	source, err := s.Get(ctx, id)
	if err != nil {
		return nil, err
	}
	generation, err := proto.NewID()
	if err != nil {
		return nil, err
	}
	err = s.Store.Write(ctx, func(tx *sql.Tx) error {
		result, err := tx.ExecContext(ctx, `UPDATE music_sources SET verify_status='running',verify_generation=?,verify_detail_json=? WHERE id=? AND script_sha256=?`, generation, validationDetail(options), id, source.SHA)
		return checkChanged(result, err)
	})
	if err != nil {
		return nil, err
	}
	return s.validate(source, generation, options), nil
}
func (s *Service) ResumeValidation() {
	rows, err := s.Store.QueryContext(s.Context, "SELECT id,script_content,script_sha256,verify_generation,verify_detail_json FROM music_sources WHERE verify_status='running'")
	if err != nil {
		return
	}
	defer rows.Close()
	for rows.Next() {
		var source Source
		var generation, detail string
		if rows.Scan(&source.ID, &source.Script, &source.SHA, &generation, &detail) == nil {
			var request verificationRequest
			_ = json.Unmarshal([]byte(detail), &request)
			s.validate(source, generation, request.Options)
		}
	}
}

func (s *Service) acquireDeviceVerifier(device string) (func(), error) {
	if device == "" {
		return func() {}, nil
	}
	s.verifyMu.Lock()
	if s.deviceSlots == nil {
		s.deviceSlots = make(map[string]*deviceVerifySlot)
	}
	slot := s.deviceSlots[device]
	if slot == nil {
		slot = &deviceVerifySlot{active: make(chan struct{}, 1)}
		s.deviceSlots[device] = slot
	}
	slot.users++
	s.verifyMu.Unlock()

	done := func() {
		s.verifyMu.Lock()
		defer s.verifyMu.Unlock()
		slot.users--
		if slot.users == 0 {
			delete(s.deviceSlots, device)
		}
	}
	select {
	case slot.active <- struct{}{}:
		return func() { <-slot.active; done() }, nil
	case <-s.Context.Done():
		done()
		return nil, s.Context.Err()
	}
}

func (s *Service) validate(source Source, generation string, options VerifyInput) <-chan musicsource.Report {
	done := make(chan musicsource.Report, 1)
	go func() {
		defer close(done)
		release, err := s.acquireDeviceVerifier(options.DeviceID)
		if err != nil {
			return
		}
		defer release()
		select {
		case <-s.Context.Done():
			return
		case s.slots <- struct{}{}:
		}
		defer func() { <-s.slots }()
		started := time.Now()
		ctx, cancel := context.WithTimeout(s.Context, 115*time.Second)
		defer cancel()
		var current bool
		err = s.Store.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM music_sources
			WHERE id=? AND script_sha256=? AND verify_generation=? AND verify_status='running')`,
			source.ID, source.SHA, generation).Scan(&current)
		if err != nil || !current {
			return
		}
		var report musicsource.Report
		if options.DeviceID == "" {
			report = (musicsource.Validator{Network: s.Network}).Verify(ctx, source.Script, options.Platforms, options.CheckLossless)
		} else {
			var err error
			if s.VerifyOnDevice == nil {
				err = errors.New("当前服务不支持节点验证")
			} else {
				report, err = s.VerifyOnDevice(ctx, options.DeviceID, source.Script, options)
			}
			if err != nil {
				report = musicsource.Report{Status: "failed", Summary: err.Error()}
			}
		}
		cancel()
		platformErrors := make(map[string]string)
		for platform, result := range report.Platforms {
			if !result.Skipped && (!result.OK || result.LosslessError != "" || result.CatalogError != "") {
				platformErrors[platform] = strings.TrimSpace(result.Error + " " + result.LosslessError + " " + result.CatalogError)
			}
		}
		level := slog.LevelInfo
		if report.Status != "verified" {
			level = slog.LevelWarn
		}
		slog.Log(s.Context, level, "music source validation", "source_id", source.ID, "device_id", options.DeviceID,
			"elapsed_ms", time.Since(started).Milliseconds(), "stage", report.Stage, "status", report.Status, "summary", report.Summary, "platform_errors", platformErrors)
		now := time.Now().UnixMilli()
		detail, _ := json.Marshal(report)
		caps, _ := json.Marshal(report.Capabilities)
		err = s.Store.Write(s.Context, func(tx *sql.Tx) error {
			result, err := tx.ExecContext(s.Context, `UPDATE music_sources SET verify_status=?,verify_summary=?,verify_detail_json=?,declared_caps_json=?,verified_at=? WHERE id=? AND script_sha256=? AND verify_generation=?`,
				report.Status, report.Summary, string(detail), string(caps), now, source.ID, source.SHA, generation)
			if err := checkChanged(result, err); err != nil {
				return err
			}
			return RecordEvent(s.Context, tx, "__chat__", "music.source.verified", map[string]any{"source_id": source.ID, "verify_status": report.Status, "verify_summary": report.Summary, "declared_caps": report.Capabilities, "verified_at": now})
		})
		if err == nil {
			done <- report
		}
	}()
	return done
}
func RecordEvent(ctx context.Context, tx *sql.Tx, device, kind string, payload any) error {
	data, err := json.Marshal(payload)
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO browser_events(device_id,event_type,payload_json) VALUES(?,?,?)`, device, kind, string(data)); err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `DELETE FROM browser_events WHERE id <= (SELECT MAX(id)-2000 FROM browser_events)`)
	return err
}
