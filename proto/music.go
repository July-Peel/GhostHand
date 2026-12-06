package proto

import (
	"cmp"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
)

const (
	MusicSourceSync         MessageType = "music.source_sync"
	MusicSourceSyncResult   MessageType = "music.source_sync_result"
	MusicSourceVerify       MessageType = "music.source_verify"
	MusicSourceVerifyResult MessageType = "music.source_verify_result"
	TTSConfigSync           MessageType = "tts.config_sync"
	TTSConfigSyncResult     MessageType = "tts.config_sync_result"
	MaxMusicScript                      = 512 << 10
	MaxMusicSources                     = 16
	MaxMusicFrame                       = 7 << 20 // JSON escaping can expand an inline script bundle.
	MaxMusicVerifyReport                = 256 << 10
	ErrMusicNoSource        ErrorCode   = "E_MUSIC_NO_SOURCE"
	ErrMusicNotFound        ErrorCode   = "E_MUSIC_NOT_FOUND"
	ErrMusicResolveFailed   ErrorCode   = "E_MUSIC_RESOLVE_FAILED"
	ErrMusicDownloadFailed  ErrorCode   = "E_MUSIC_DOWNLOAD_FAILED"
	ErrTTSAuthFailed        ErrorCode   = "E_TTS_AUTH_FAILED"
	ErrTTSSynthFailed       ErrorCode   = "E_TTS_SYNTH_FAILED"
	ErrTTSFileUnreadable    ErrorCode   = "E_TTS_FILE_UNREADABLE"
	ErrPlayerUnavailable    ErrorCode   = "E_PLAYER_UNAVAILABLE"
	ErrPlaybackDecodeFailed ErrorCode   = "E_PLAYBACK_DECODE_FAILED"
)

type MusicPlatformCaps struct {
	Actions  []string `json:"actions"`
	Qualitys []string `json:"qualitys"`
}
type MusicUpdateAlert struct {
	Log       string `json:"log"`
	UpdateURL string `json:"update_url,omitempty"`
}
type MusicSourceItem struct {
	ID                string   `json:"id"`
	Name              string   `json:"name"`
	Version           string   `json:"version"`
	Priority          int      `json:"priority"`
	SHA256            string   `json:"sha256"`
	Script            string   `json:"script,omitempty"`
	FetchURL          string   `json:"fetch_url,omitempty"`
	VerifiedPlatforms []string `json:"verified_platforms,omitempty"`
	FailedPlatforms   []string `json:"failed_platforms,omitempty"`
}
type MusicSourceSyncPayload struct {
	OperationID  string            `json:"operation_id"`
	BundleHash   string            `json:"bundle_hash"`
	Sources      []MusicSourceItem `json:"sources"`
	ProxyURL     string            `json:"proxy_url,omitempty"`
	AllowedHosts []string          `json:"allowed_hosts,omitempty"`
}
type MusicSourceVerifyPayload struct {
	ID            string   `json:"id"`
	Script        string   `json:"script"`
	Platforms     []string `json:"platforms,omitempty"`
	CheckLossless bool     `json:"check_lossless"`
}
type MusicSourceVerifyReply struct {
	ID     string          `json:"id"`
	Report json.RawMessage `json:"report,omitempty"`
	Error  string          `json:"error,omitempty"`
}
type LoadedMusicSourceStatus struct {
	ID          string                       `json:"id"`
	Name        string                       `json:"name"`
	SHA256      string                       `json:"sha256"`
	State       string                       `json:"state"`
	InitMs      int64                        `json:"init_ms"`
	Sources     map[string]MusicPlatformCaps `json:"sources,omitempty"`
	UpdateAlert *MusicUpdateAlert            `json:"update_alert,omitempty"`
	Error       string                       `json:"error,omitempty"`
}
type MusicSourceSyncResultPayload struct {
	OperationID       string                    `json:"operation_id"`
	AppliedBundleHash string                    `json:"applied_bundle_hash"`
	State             string                    `json:"state"`
	Detail            string                    `json:"detail"`
	LoadedSources     []LoadedMusicSourceStatus `json:"loaded_sources"`
	AppliedAt         int64                     `json:"applied_at"`
}
type TTSConfigSyncPayload struct {
	ConfigSHA256    string `json:"config_sha256"`
	Provider        string `json:"provider"`
	Voice           string `json:"voice"`
	Rate            string `json:"rate"`
	Pitch           string `json:"pitch"`
	VolumePct       int    `json:"volume_pct"`
	MusicPolicy     string `json:"music_policy"`
	MarqueeMode     string `json:"marquee_mode"`
	EdgeEndpoint    string `json:"edge_endpoint"`
	EdgeClientToken string `json:"edge_client_token"`
	EdgeChromiumVer string `json:"edge_chromium_ver"`
	EdgeSecGECVer   string `json:"edge_sec_gec_ver"`
	ProxyURL        string `json:"proxy_url,omitempty"`
}
type TTSSyncResult struct {
	ConfigSHA256 string `json:"config_sha256"`
	Error        string `json:"error,omitempty"`
}

func SHA256(data []byte) string {
	h := sha256.Sum256(data)
	return hex.EncodeToString(h[:])
}
func MusicBundleHash(items []MusicSourceItem) string {
	if len(items) == 0 {
		return ""
	}
	ordered := slices.Clone(items)
	slices.SortFunc(ordered, func(a, b MusicSourceItem) int {
		return cmp.Or(cmp.Compare(a.Priority, b.Priority), cmp.Compare(a.ID, b.ID))
	})
	var b strings.Builder
	for _, i := range ordered {
		fmt.Fprintf(&b, "%s:%s:%d\n", i.ID, i.SHA256, i.Priority)
	}
	return SHA256([]byte(b.String()))
}
func (c TTSConfigSyncPayload) Hash() string {
	c.ConfigSHA256 = ""
	b, _ := json.Marshal(c)
	return SHA256(b)
}

type AudioSubtitle struct {
	StartMS int64  `json:"start_ms"`
	EndMS   int64  `json:"end_ms"`
	Text    string `json:"text"`
}
type AudioPlay struct {
	Channel     string          `json:"channel"`
	SessionID   string          `json:"session_id"`
	ChunkIndex  int             `json:"chunk_index"`
	Revision    int             `json:"revision,omitempty"`
	TotalChunks int             `json:"total_chunks"`
	StreamURL   string          `json:"stream_url"`
	MIMEType    string          `json:"mime_type"`
	Title       string          `json:"title"`
	Artist      string          `json:"artist,omitempty"`
	Subtitle    string          `json:"subtitle"`
	BadgeLabel  string          `json:"badge_label"`
	Voice       string          `json:"voice,omitempty"`
	VolumePct   int             `json:"volume_pct"`
	DurationMS  int64           `json:"duration_ms"`
	MusicPolicy string          `json:"music_policy"`
	MarqueeMode string          `json:"marquee_mode"`
	Subtitles   []AudioSubtitle `json:"subtitles"`
}
type AudioState struct {
	Channel    string `json:"channel"`
	SessionID  string `json:"session_id"`
	ChunkIndex int    `json:"chunk_index"`
	Revision   int    `json:"revision,omitempty"`
	State      string `json:"state"`
	Reason     string `json:"reason"`
	PositionMS int64  `json:"position_ms"`
	DurationMS int64  `json:"duration_ms"`
	VolumePct  int    `json:"volume_pct"`
	Error      string `json:"error"`
}
