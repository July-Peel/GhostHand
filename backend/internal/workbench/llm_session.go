package workbench

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"time"

	"ghosthand/backend/internal/brain"
	"ghosthand/backend/internal/settings"
	"ghosthand/proto"
)

type persistedSession struct {
	gate                        chan struct{}
	session                     brain.Session
	endpoint, model             string
	instructionsHash, toolsHash string
	turns                       int
	quickMessageID              int64
}

type deviceTurn struct {
	memory         *persistedSession
	rollback       func()
	quickMessageID int64
	compactions    int
	snapshot       brain.Snapshot
}

type LLMSessionMetrics struct {
	SessionTokens   int     `json:"session_tokens"`
	CachedTokens    int     `json:"cached_tokens"`
	CacheHitRate    float64 `json:"cache_hit_rate"`
	CompactionCount int     `json:"compaction_count"`
}

func (s *Service) acquireDeviceSession(ctx context.Context, device string) (*persistedSession, error) {
	s.llmMu.Lock()
	if s.llmSessions == nil {
		s.llmSessions = make(map[string]*persistedSession)
	}
	memory := s.llmSessions[device]
	if memory == nil {
		memory = &persistedSession{gate: make(chan struct{}, 1)}
		s.llmSessions[device] = memory
	}
	s.llmMu.Unlock()

	select {
	case memory.gate <- struct{}{}:
		return memory, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (s *Service) loadDeviceSession(ctx context.Context, device string, memory *persistedSession) error {
	var snapshot brain.Snapshot
	var input, starts string
	err := s.store.QueryRowContext(ctx, `SELECT session_id,endpoint,model,instructions_hash,tools_hash,
		input_json,turn_starts_json,turn_count,compaction_count,last_input_tokens,last_cached_tokens,
		total_input_tokens,total_cached_tokens,total_output_tokens,compact_supported,cache_key_supported,quick_message_id
		FROM device_llm_sessions WHERE device_id=?`, device).Scan(&snapshot.ID, &memory.endpoint, &memory.model,
		&memory.instructionsHash, &memory.toolsHash, &input, &starts, &memory.turns, &snapshot.CompactionCount,
		&snapshot.Last.InputTokens, &snapshot.Last.CachedTokens, &snapshot.Total.InputTokens, &snapshot.Total.CachedTokens,
		&snapshot.Total.OutputTokens, &snapshot.CompactSupported, &snapshot.CacheKeySupported, &memory.quickMessageID)
	if errors.Is(err, sql.ErrNoRows) {
		return nil
	}
	if err != nil {
		return err
	}
	snapshot.Input = json.RawMessage(input)
	if err := json.Unmarshal([]byte(starts), &snapshot.TurnStarts); err != nil {
		return err
	}
	return memory.session.Restore(snapshot)
}

func saveDeviceSession(ctx context.Context, tx *sql.Tx, device string, memory *persistedSession,
	snapshot brain.Snapshot, turns int, quickMessageID, now int64) error {
	starts, err := json.Marshal(snapshot.TurnStarts)
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO device_llm_sessions
		(device_id,session_id,endpoint,model,instructions_hash,tools_hash,input_json,turn_starts_json,turn_count,
		 compaction_count,last_input_tokens,last_cached_tokens,total_input_tokens,total_cached_tokens,total_output_tokens,
		 compact_supported,cache_key_supported,quick_message_id,updated_at)
		VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
		ON CONFLICT(device_id) DO UPDATE SET session_id=excluded.session_id,endpoint=excluded.endpoint,model=excluded.model,
		instructions_hash=excluded.instructions_hash,tools_hash=excluded.tools_hash,input_json=excluded.input_json,
		turn_starts_json=excluded.turn_starts_json,turn_count=excluded.turn_count,compaction_count=excluded.compaction_count,
		last_input_tokens=excluded.last_input_tokens,last_cached_tokens=excluded.last_cached_tokens,
		total_input_tokens=excluded.total_input_tokens,total_cached_tokens=excluded.total_cached_tokens,
		total_output_tokens=excluded.total_output_tokens,compact_supported=excluded.compact_supported,
		cache_key_supported=excluded.cache_key_supported,quick_message_id=excluded.quick_message_id,updated_at=excluded.updated_at`,
		device, snapshot.ID, memory.endpoint, memory.model, memory.instructionsHash, memory.toolsHash,
		string(snapshot.Input), string(starts), turns, snapshot.CompactionCount, snapshot.Last.InputTokens, snapshot.Last.CachedTokens,
		snapshot.Total.InputTokens, snapshot.Total.CachedTokens, snapshot.Total.OutputTokens, snapshot.CompactSupported,
		snapshot.CacheKeySupported, quickMessageID, now)
	return err
}

func (s *Service) startDeviceTurn(ctx context.Context, task brainTask, turn *deviceTurn, config settings.Configuration,
	instructions string, tools []proto.MCPTool, prompt, routing string) error {
	memory := turn.memory
	session := &memory.session
	if session.State().ID == "" {
		if err := s.loadDeviceSession(ctx, task.device, memory); err != nil {
			return err
		}
	}

	messageID, err := s.turnMessageID(ctx, task.id)
	if err != nil {
		return err
	}
	if err := session.Configure(config.Endpoint, config.Secret, config.Label, instructions, tools); err != nil {
		return err
	}
	fresh := session.State().ID == ""
	switchModel := !fresh && (memory.endpoint != config.Endpoint || memory.model != config.Label)
	instructionsHash, toolsHash := session.PrefixHashes()
	if fresh || switchModel || memory.instructionsHash != instructionsHash || memory.toolsHash != toolsHash {
		restore := session.Checkpoint()
		if fresh || switchModel {
			var history []brain.Message
			if fresh || session.HasOpaqueMemory() {
				history, err = s.previousChatText(ctx, task.device, messageID)
				if err != nil {
					return err
				}
			}
			id, err := proto.NewID()
			if err != nil {
				return err
			}
			if fresh {
				session.ResetRoute("gh_" + id)
				session.AppendHistory(history)
			} else {
				session.SanitizeForModelSwitch("gh_"+id, history)
			}
		}
		metadata := persistedSession{
			endpoint: config.Endpoint, model: config.Label, instructionsHash: instructionsHash, toolsHash: toolsHash,
		}
		snapshot, err := session.Snapshot()
		if err == nil {
			err = s.writeBrainReady(ctx, task.id, func(tx *sql.Tx) error {
				return saveDeviceSession(ctx, tx, task.device, &metadata, snapshot, memory.turns, memory.quickMessageID, time.Now().UnixMilli())
			})
		}
		if err != nil {
			restore()
			return err
		}
		memory.endpoint, memory.model = metadata.endpoint, metadata.model
		memory.instructionsHash, memory.toolsHash = metadata.instructionsHash, metadata.toolsHash
	}
	turn.rollback = session.Checkpoint()
	turn.compactions = session.State().CompactionCount
	turn.quickMessageID = memory.quickMessageID
	images, err := s.loadTaskUserImages(ctx, task.id)
	if err != nil {
		return err
	}
	if prompt == "" && len(images) > 0 {
		prompt = imageAnalysisPrompt
	} else if prompt != "" && len(images) == 0 {
		image, err := s.previousVisualAttachment(ctx, task.device, messageID)
		if err != nil {
			return err
		}
		if image != "" {
			if data, err := s.loadModelImage(ctx, image); err == nil {
				images = append(images, brain.Image{ID: image, JPEG: data})
				prompt += "\n\n[附图来自紧邻上一条消息。]"
			}
		}
	}
	if task.device != FreeChatDeviceID {
		notes, cursor, err := s.quickCommandNotes(ctx, task.device, memory.quickMessageID)
		if err != nil {
			return err
		}
		turn.quickMessageID = cursor
		if notes != "" {
			prompt += "\n\n" + notes
		}
	}
	if routing != "" {
		prompt += "\n\n" + routing
	}
	session.AppendUserTurn(prompt, images)
	return nil
}

func (s *Service) turnMessageID(ctx context.Context, task string) (int64, error) {
	var id int64
	err := s.store.QueryRowContext(ctx, `SELECT COALESCE(
		(SELECT MIN(id) FROM chat_messages WHERE task_id=t.id AND sender='user' AND type='text'),
		(SELECT MIN(id) FROM chat_messages WHERE device_id=t.device_id AND created_at>=t.created_at),
		(SELECT COALESCE(MAX(id),0)+1 FROM chat_messages WHERE device_id=t.device_id))
		FROM tasks t WHERE t.id=?`, task).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		err = errBrainInactive
	}
	return id, err
}

// The visible transcript is used once for pre-upgrade chats, or when changing
// models makes an opaque checkpoint unusable.
func (s *Service) previousChatText(ctx context.Context, device string, before int64) ([]brain.Message, error) {
	rows, err := s.store.QueryContext(ctx, `SELECT CASE m.sender WHEN 'agent' THEN 'assistant' ELSE 'user' END,
		substr(m.text,1,2000) FROM chat_messages m LEFT JOIN tasks t ON t.id=m.task_id
		WHERE m.device_id=? AND m.id<? AND m.sender IN ('user','agent') AND m.type='text' AND m.text<>''
		AND (m.task_id IS NULL OR (t.source IN ('brain','chat') AND t.state='succeeded'))
		ORDER BY m.id DESC LIMIT 20`, device, before)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var history []brain.Message
	for rows.Next() {
		var message brain.Message
		if err := rows.Scan(&message.Role, &message.Text); err != nil {
			return nil, err
		}
		history = append(history, message)
	}
	slices.Reverse(history)
	return history, rows.Err()
}

func (s *Service) previousVisualAttachment(ctx context.Context, device string, before int64) (string, error) {
	var text, task string
	var created int64
	err := s.store.QueryRowContext(ctx, `SELECT text,COALESCE(task_id,''),created_at FROM chat_messages
		WHERE device_id=? AND id<? AND sender='user' AND type='text' ORDER BY id DESC LIMIT 1`, device, before).
		Scan(&text, &task, &created)
	if errors.Is(err, sql.ErrNoRows) {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	if time.Now().UnixMilli()-created > (10 * time.Minute).Milliseconds() {
		return "", nil
	}
	var image string
	switch strings.ToLower(strings.TrimSpace(text)) {
	case "":
		err = s.store.QueryRowContext(ctx, `SELECT id FROM attachments WHERE task_id=? AND upload_id`+userUploadIDs+
			` ORDER BY upload_id DESC LIMIT 1`, task).Scan(&image)
	case "/screenshot", "截图":
		err = s.store.QueryRowContext(ctx, `SELECT json_extract(m.payload_json,'$.id') FROM chat_messages m
			JOIN tasks t ON t.id=m.task_id WHERE m.device_id=? AND t.source='quick' AND t.capability=?
			AND m.type='media' AND (t.id=? OR (?='' AND t.created_at=?)) ORDER BY m.id DESC LIMIT 1`,
			device, proto.ScreenCapture, task, task, created).Scan(&image)
	}
	if errors.Is(err, sql.ErrNoRows) {
		return "", nil
	}
	return image, err
}

func (s *Service) quickCommandNotes(ctx context.Context, device string, after int64) (string, int64, error) {
	rows, err := s.store.QueryContext(ctx, `SELECT m.id,m.type,m.payload_json,t.capability
		FROM chat_messages m JOIN tasks t ON t.id=m.task_id WHERE m.device_id=? AND m.id>?
		AND t.source='quick' AND m.type IN ('status_card','media') ORDER BY m.id DESC LIMIT 10`, device, after)
	if err != nil {
		return "", after, err
	}
	defer rows.Close()
	var notes []string
	for rows.Next() {
		var id int64
		var kind, payload string
		var capability proto.CapabilityID
		if err := rows.Scan(&id, &kind, &payload, &capability); err != nil {
			return "", after, err
		}
		command := commandFor(capability)
		if command.Slash == "" {
			continue
		}
		after = max(after, id)
		if kind == "media" {
			var card MediaCard
			if json.Unmarshal([]byte(payload), &card) == nil {
				notes = append(notes, fmt.Sprintf("[期间用户执行了快捷指令 %s，截图附件 ID: %s]", command.Slash, card.ID))
			}
		} else {
			notes = append(notes, fmt.Sprintf("[期间用户执行了快捷指令 %s，状态快照: %s]", command.Slash, limitText(payload, 800)))
		}
	}
	slices.Reverse(notes)
	return strings.Join(notes, "\n"), after, rows.Err()
}

func (t *deviceTurn) prepare() error {
	t.memory.session.FinishTurn()
	var err error
	t.snapshot, err = t.memory.session.Snapshot()
	return err
}

func (t *deviceTurn) save(ctx context.Context, tx *sql.Tx, task brainTask, now int64) error {
	if err := saveDeviceSession(ctx, tx, task.device, t.memory, t.snapshot, t.memory.turns+1, t.quickMessageID, now); err != nil {
		return err
	}
	if t.snapshot.CompactionCount > t.compactions {
		_, err := tx.ExecContext(ctx, `INSERT INTO chat_messages(device_id,sender,type,text,task_id,created_at)
			VALUES (?,'system','system',?, ?,?)`, task.device, "已自动压缩较早对话上下文。", task.id, now)
		return err
	}
	return nil
}

func (t *deviceTurn) committed(device string) {
	t.rollback = nil
	t.memory.turns++
	t.memory.quickMessageID = t.quickMessageID
	slog.Debug("LLM session usage", "device", device, "input_tokens", t.snapshot.Last.InputTokens,
		"cached_tokens", t.snapshot.Last.CachedTokens, "cache_hit_rate", cacheHitRate(t.snapshot.Total.InputTokens, t.snapshot.Total.CachedTokens),
		"compaction_count", t.snapshot.CompactionCount)
}

func (t *deviceTurn) abort(ctx context.Context, s *Service, device string) {
	if t.rollback == nil {
		return
	}
	attempt := t.memory.session.State()
	t.rollback()
	previous := t.memory.session.State()
	if attempt.Total == previous.Total && attempt.CompactSupported == previous.CompactSupported &&
		attempt.CacheKeySupported == previous.CacheKeySupported {
		return
	}
	// Count requests processed by the provider even if the turn was interrupted.
	// This update cannot recreate a row removed by clear or device deletion.
	t.memory.session.RetainRequestStats(attempt)
	writeCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	err := s.store.Write(writeCtx, func(tx *sql.Tx) error {
		_, err := tx.ExecContext(writeCtx, `UPDATE device_llm_sessions SET total_input_tokens=?,total_cached_tokens=?,
			total_output_tokens=?,compact_supported=?,cache_key_supported=? WHERE device_id=? AND session_id=?`,
			attempt.Total.InputTokens, attempt.Total.CachedTokens, attempt.Total.OutputTokens,
			attempt.CompactSupported, attempt.CacheKeySupported, device, attempt.ID)
		return err
	})
	if err != nil && ctx.Err() == nil {
		slog.Error("save interrupted LLM request usage", "device", device, "error", err)
	}
}

func cacheHitRate(input, cached int) float64 {
	if input <= 0 {
		return 0
	}
	return float64(cached) / float64(input)
}
