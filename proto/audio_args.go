package proto

import (
	"bytes"
	"encoding/json"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
)

type AudioArgs struct {
	Keyword       string `json:"keyword"`
	Platform      string `json:"platform"`
	Page          int    `json:"page"`
	Limit         int    `json:"limit"`
	TrackID       string `json:"track_id"`
	SongID        string `json:"song_id"`
	Quality       string `json:"quality"`
	SaveDir       string `json:"save_dir"`
	Filename      string `json:"filename"`
	IncludeLyric  bool   `json:"include_lyric"`
	Overwrite     bool   `json:"overwrite"`
	Path          string `json:"path"`
	Volume        *int   `json:"volume_pct"`
	ShowLyric     *bool  `json:"show_lyric"`
	SaveLocal     bool   `json:"save_local"`
	Marquee       string `json:"marquee_mode"`
	Action        string `json:"action"`
	Position      *int64 `json:"position_ms"`
	Text          string `json:"text"`
	File          string `json:"file_path"`
	Clipboard     bool   `json:"from_clipboard"`
	Title         string `json:"title"`
	Artist        string `json:"artist"`
	Voice         string `json:"voice"`
	Rate          string `json:"rate"`
	Pitch         string `json:"pitch"`
	Style         string `json:"style_preset"`
	CleanMarkdown *bool  `json:"clean_markdown"`
	Policy        string `json:"music_policy"`
	SaveAudio     string `json:"save_audio_path"`
	Locale        string `json:"locale"`
}
type audioProperty struct {
	Type                 string
	Enum                 []string
	MinLength, MaxLength int
	Minimum, Maximum     *int
}

// Covers 50,000 Unicode code points even when supplementary characters are escaped.
const MaxSpeechToolArgsSize = 640 << 10

func ValidateAudio(name string, raw json.RawMessage) (AudioArgs, error) {
	var args AudioArgs
	index := slices.IndexFunc(AudioTools, func(tool MCPTool) bool { return tool.Name == name })
	limit := MaxToolArgsSize
	if name == ToolTTSSpeak {
		limit = MaxSpeechToolArgsSize
	}
	if index < 0 || len(raw) > limit {
		return args, ErrToolArguments
	}
	var values map[string]json.RawMessage
	if len(raw) == 0 {
		raw = json.RawMessage("{}")
	}
	if json.Unmarshal(raw, &values) != nil || values == nil || json.Unmarshal(raw, &args) != nil {
		return args, ErrToolArguments
	}
	var schema struct {
		Properties map[string]audioProperty
		Required   []string
	}
	if json.Unmarshal(AudioTools[index].InputSchema, &schema) != nil {
		return args, ErrToolArguments
	}
	for _, key := range schema.Required {
		if _, ok := values[key]; !ok {
			return args, ErrToolArguments
		}
	}
	for k, v := range values {
		p, ok := schema.Properties[k]
		if !ok || bytes.Equal(bytes.TrimSpace(v), []byte("null")) {
			return args, ErrToolArguments
		}
		switch p.Type {
		case "string":
			var s string
			if json.Unmarshal(v, &s) != nil {
				return args, ErrToolArguments
			}
			n := utf8.RuneCountInString(s)
			if n < p.MinLength || p.MaxLength != 0 && n > p.MaxLength || len(p.Enum) > 0 && !slices.Contains(p.Enum, s) {
				return args, ErrToolArguments
			}
		case "integer":
			var i int
			if json.Unmarshal(v, &i) != nil || p.Minimum != nil && i < *p.Minimum || p.Maximum != nil && i > *p.Maximum {
				return args, ErrToolArguments
			}
		case "boolean":
			var b bool
			if json.Unmarshal(v, &b) != nil {
				return args, ErrToolArguments
			}
		}
	}
	args.TrackID = strings.TrimSpace(args.TrackID)
	args.Path = strings.TrimSpace(args.Path)
	args.File = strings.TrimSpace(args.File)
	args.SongID = strings.TrimSpace(args.SongID)
	args.Platform = strings.TrimSpace(args.Platform)
	args.Title = strings.TrimSpace(args.Title)
	switch name {
	case ToolMusicSearch:
		if strings.TrimSpace(args.Keyword) == "" {
			return args, ErrToolArguments
		}
		if args.Platform == "" {
			args.Platform = "all"
		}
		if args.Page == 0 {
			args.Page = 1
		}
		if args.Limit == 0 {
			args.Limit = 10
		}
	case ToolMusicDownload, ToolMusicPlay:
		if args.TrackID == "" && strings.TrimSpace(args.Keyword) == "" && !(name == ToolMusicPlay && args.Path != "") && !(name == ToolMusicDownload && args.Platform != "" && args.SongID != "" && args.Title != "") {
			return args, ErrToolArguments
		}
		if args.Quality == "" {
			args.Quality = "320k"
		}
		if args.Marquee == "" {
			args.Marquee = "flash_then_banner"
		}
		if args.Filename != "" && !validAudioFilename(args.Filename) {
			return args, ErrToolArguments
		}
	case ToolMusicControl, ToolTTSControl:
		if args.Action == "seek" && args.Position == nil || args.Action == "volume" && args.Volume == nil || args.Action == "marquee" && args.Marquee == "" {
			return args, ErrToolArguments
		}
	case ToolTTSSpeak:
		count := 0
		for _, provided := range []bool{strings.TrimSpace(args.Text) != "", args.File != "", args.Clipboard} {
			if provided {
				count++
			}
		}
		if count != 1 {
			return args, ErrToolArguments
		}
		if args.Style == "" {
			args.Style = "default"
		}
	case ToolTTSVoices:
		if args.Locale == "" {
			args.Locale = "zh-CN"
		}
	}
	return args, nil
}

func validAudioFilename(name string) bool {
	if strings.Contains(name, "..") || strings.ContainsAny(name, "/\\:*?\"<>|") ||
		strings.Trim(name, ". ") != name || strings.IndexFunc(name, unicode.IsControl) >= 0 {
		return false
	}
	base, _, _ := strings.Cut(strings.ToUpper(name), ".")
	base = strings.TrimRight(base, " ")
	switch base {
	case "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$":
		return false
	}
	for _, prefix := range []string{"COM", "LPT"} {
		if suffix, ok := strings.CutPrefix(base, prefix); ok && utf8.RuneCountInString(suffix) == 1 && strings.Contains("123456789¹²³", suffix) {
			return false
		}
	}
	return true
}
