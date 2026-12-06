package musicsource

import (
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"path"
	"regexp"
	"strconv"
	"strings"
)

var errTrialAudio = errors.New("trial or incomplete audio clip")

// IsTrialAudio identifies unusable previews found before or during a transfer.
func IsTrialAudio(err error) bool { return errors.Is(err, errTrialAudio) }

const (
	tierLossless = iota + 1
	tierHigh
	tierStandard
)

type AudioCheckResult struct {
	BitrateKbps   float64
	IsLossless    bool
	EffectiveTier int
}

func isTrialOrPlaceholderURL(u *url.URL) bool {
	p, q := strings.ToLower(u.Path), strings.ToLower(u.RawQuery)
	if hasAnyMarker(p, "/nf/resource/", "/preview/") {
		return true
	}
	for _, marker := range []string{"free_trial", "freetrial", "trial_audio", "preview_30s"} {
		if strings.Contains(p, marker) || strings.Contains(q, marker) {
			return true
		}
	}
	base := path.Base(p)
	return strings.HasPrefix(base, "rs01") || strings.HasPrefix(base, "rs02")
}

func qualityTier(quality string) int {
	switch Quality(quality) {
	case "128k":
		return tierStandard
	case "192k", "320k":
		return tierHigh
	default:
		return tierLossless
	}
}

func (check AudioCheckResult) quality(requested string) string {
	switch check.EffectiveTier {
	case tierLossless:
		if qualityTier(requested) == tierLossless {
			return Quality(requested)
		}
		return "flac"
	case tierHigh:
		if check.BitrateKbps >= 300 || check.BitrateKbps == 0 && Quality(requested) == "320k" {
			return "320k"
		}
		if check.BitrateKbps == 0 && Quality(requested) == "128k" {
			return "128k"
		}
		return "192k"
	default:
		return "128k"
	}
}

func validateCompleteAudio(audio Audio, track Track, _ string) (AudioCheckResult, error) {
	if audio.Size >= 0 {
		return ValidateAudioSize(audio.Format, audio.Size, track.DurationMS)
	}
	// Unknown-length bodies are provisional. Playback and download check the
	// final byte count before handing them to the player or publishing a file.
	if losslessFormat(audio.Format) {
		return AudioCheckResult{EffectiveTier: tierLossless}, nil
	}
	return AudioCheckResult{EffectiveTier: tierStandard}, nil
}

func losslessFormat(format string) bool { return format == "flac" || format == "wav" }

// ValidateAudioSize estimates bitrate against the recording's catalog duration.
// With no duration, it uses conservative size floors to classify the audio.
func ValidateAudioSize(format string, size, durationMS int64) (AudioCheckResult, error) {
	if size < 0 {
		return AudioCheckResult{}, errors.New("audio size is unknown")
	}
	lossless := losslessFormat(format)
	standard, high := 60.0, 150.0
	switch format {
	case "flac", "wav", "aac", "m4a", "ogg":
	case "mp3":
		standard, high = 80, 160
	default:
		return AudioCheckResult{}, fmt.Errorf("unsupported audio format %q", format)
	}
	check := AudioCheckResult{EffectiveTier: tierStandard}
	if durationMS > 0 {
		check.BitrateKbps = float64(size) * 8 / float64(durationMS)
	}
	shortFloor := int64(128 << 10)
	if lossless {
		standard, shortFloor = 350, 256<<10
	}
	trial := func() (AudioCheckResult, error) {
		return AudioCheckResult{}, fmt.Errorf("%w: %s, %d bytes, %.1f kbps", errTrialAudio, format, size, check.BitrateKbps)
	}
	switch {
	case durationMS >= 45_000:
		if check.BitrateKbps < standard {
			return trial()
		}
	case durationMS > 0:
		if size < shortFloor {
			return trial()
		}
	case size < 1<<20:
		return trial()
	case lossless && size < 4<<20:
		return AudioCheckResult{}, errors.New("lossless audio size cannot be verified without a track duration")
	}
	if lossless {
		check.IsLossless, check.EffectiveTier = true, tierLossless
	} else if check.BitrateKbps >= high || durationMS <= 0 && size >= 2<<20 {
		check.EffectiveTier = tierHigh
	}
	return check, nil
}

var rateCode = regexp.MustCompile(`\b429\b`)
var httpStatusCode = regexp.MustCompile(`(?i)\bHTTP(?:/\d(?:\.\d)?)?(?:\s+status)?\s+([1-5]\d{2})\b`)

func errorHTTPStatus(err error, status int) int {
	if status >= 400 || err == nil {
		return status
	}
	if match := httpStatusCode.FindStringSubmatch(err.Error()); len(match) > 0 {
		status, _ = strconv.Atoi(match[1])
	}
	return status
}

func rateLimitError(err error, status int) bool {
	return errorHTTPStatus(err, status) == http.StatusTooManyRequests || err != nil &&
		(rateCode.MatchString(err.Error()) || hasAnyMarker(strings.ToLower(err.Error()), "限流", "too many requests", "rate limit",
			"频繁", "请求过速", "请求过快", "操作过快", "请稍后再试", "too fast", "秒内仅允许", "秒内只允许"))
}

func hasAnyMarker(message string, markers ...string) bool {
	for _, marker := range markers {
		if strings.Contains(message, marker) {
			return true
		}
	}
	return false
}
