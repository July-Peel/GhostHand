package edgetts

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"time"

	"ghosthand/proto"
)

type Voice struct {
	ID          string   `json:"id"`
	Name        string   `json:"short_name"`
	Gender      string   `json:"gender"`
	Locale      string   `json:"locale"`
	Style       string   `json:"style"`
	Recommended []string `json:"recommended_for"`
}

var voices = []Voice{
	{"zh-CN-YunxiNeural", "云希", "Male", "zh-CN", "阳光自然", []string{"日常对话", "文档朗读"}},
	{"zh-CN-YunjianNeural", "云健", "Male", "zh-CN", "沉稳浑厚", []string{"古诗", "史书", "新闻"}},
	{"zh-CN-XiaoxiaoNeural", "晓晓", "Female", "zh-CN", "温暖自然", []string{"文档朗读", "日常播报"}},
	{"zh-CN-XiaoyiNeural", "晓伊", "Female", "zh-CN", "清脆活泼", []string{"故事"}},
	{"zh-CN-YunyangNeural", "云扬", "Male", "zh-CN", "专业播音", []string{"正式文档", "报告"}},
	{"zh-CN-liaoning-XiaobeiNeural", "晓北", "Female", "zh-CN-liaoning", "东北方言", nil},
	{"zh-CN-shaanxi-XiaoniNeural", "晓妮", "Female", "zh-CN-shaanxi", "陕西方言", nil},
	{"zh-HK-HiuGaaiNeural", "晓佳", "Female", "zh-HK", "粤语", nil},
}

func Voices(locale string) []Voice {
	result := []Voice{}
	for _, v := range voices {
		if matchesLocale(v.Locale, locale) {
			result = append(result, v)
		}
	}
	return result
}
func matchesLocale(value, locale string) bool {
	return locale == "" || strings.EqualFold(value, locale) || strings.HasPrefix(strings.ToLower(value), strings.ToLower(locale)+"-")
}
func VoiceID(s string) string {
	for _, v := range voices {
		if v.Name == s || strings.EqualFold(v.ID, s) {
			return v.ID
		}
	}
	return s
}
func VoiceName(s string) string {
	for _, v := range voices {
		if v.ID == s {
			return v.Name
		}
	}
	return s
}
func Defaults() proto.TTSConfigSyncPayload {
	return proto.TTSConfigSyncPayload{
		Provider: "edge_tts", Voice: "zh-CN-YunxiNeural", Rate: "+0%", Pitch: "+0Hz", VolumePct: 90, MusicPolicy: "pause", MarqueeMode: "flash_then_banner",
		EdgeEndpoint:    "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1",
		EdgeClientToken: "6A5AA1D4EAFF4E9FB37E23D68491D6F4", EdgeChromiumVer: "143.0.3650.75", EdgeSecGECVer: "2-143.0.3650.75",
	}
}

var (
	voicePattern   = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9-]{2,79}$`)
	ratePattern    = regexp.MustCompile(`^[+-](?:[0-9]{1,2}|100)%$`)
	pitchPattern   = regexp.MustCompile(`^[+-][0-9]{1,3}Hz$`)
	versionPattern = regexp.MustCompile(`^[0-9]+(?:\.[0-9]+){3}$`)
	gecPattern     = regexp.MustCompile(`^[0-9]+-[0-9]+(?:\.[0-9]+){3}$`)
)

func ValidateConfig(c proto.TTSConfigSyncPayload) error {
	if !voicePattern.MatchString(c.Voice) || !ratePattern.MatchString(c.Rate) || !pitchPattern.MatchString(c.Pitch) || c.VolumePct < 0 || c.VolumePct > 100 {
		return errors.New("invalid voice, rate, pitch or volume")
	}
	switch c.MusicPolicy {
	case "pause", "duck", "keep":
	default:
		return errors.New("invalid music policy")
	}
	switch c.MarqueeMode {
	case "flash_then_banner", "full", "banner_only", "silent":
	default:
		return errors.New("invalid marquee mode")
	}
	u, err := url.Parse(c.EdgeEndpoint)
	if err != nil || u.Hostname() == "" || u.User != nil || u.Fragment != "" {
		return errors.New("invalid speech endpoint")
	}
	switch c.Provider {
	case "edge_tts", "server_proxy":
		if c.Provider == "server_proxy" && (u.Scheme == "http" || u.Scheme == "https") {
			break
		}
		if u.Scheme != "wss" || c.EdgeClientToken == "" || !versionPattern.MatchString(c.EdgeChromiumVer) || !gecPattern.MatchString(c.EdgeSecGECVer) {
			return errors.New("invalid Edge speech protocol configuration")
		}
	case "openai_compatible":
		if u.Scheme != "https" && u.Scheme != "http" {
			return errors.New("speech proxy requires an HTTP endpoint")
		}
	default:
		return errors.New("invalid speech provider")
	}
	if c.ProxyURL != "" {
		p, err := url.Parse(c.ProxyURL)
		if err != nil || p.Hostname() == "" || (p.Scheme != "https" && p.Scheme != "http") {
			return errors.New("invalid HTTP proxy")
		}
	}
	return nil
}

func (c Client) OnlineVoices(ctx context.Context, locale string) ([]Voice, error) {
	if err := ValidateConfig(c.Config); err != nil {
		return nil, err
	}
	if c.Config.Provider != "edge_tts" {
		return Voices(locale), nil
	}
	result, serverTime, err := c.onlineVoices(ctx, locale)
	if err != nil && !serverTime.IsZero() {
		c = c.correctClock(serverTime)
		result, _, err = c.onlineVoices(ctx, locale)
	}
	return result, err
}

func (c Client) onlineVoices(ctx context.Context, locale string) ([]Voice, time.Time, error) {
	u, err := url.Parse(c.Config.EdgeEndpoint)
	if err != nil {
		return nil, time.Time{}, err
	}
	u.Scheme = "https"
	u.Path = strings.TrimSuffix(u.Path, "/edge/v1") + "/voices/list"
	q := u.Query()
	q.Set("trustedclienttoken", c.Config.EdgeClientToken)
	q.Set("Sec-MS-GEC", c.signature(time.Now()))
	q.Set("Sec-MS-GEC-Version", c.Config.EdgeSecGECVer)
	u.RawQuery = q.Encode()
	req, err := http.NewRequestWithContext(ctx, "GET", u.String(), nil)
	if err != nil {
		return nil, time.Time{}, err
	}
	req.Header = c.headers()
	req.Header.Del("Origin")
	major, _, _ := strings.Cut(c.Config.EdgeChromiumVer, ".")
	req.Header.Set("Sec-CH-UA", fmt.Sprintf(`" Not;A Brand";v="99", "Microsoft Edge";v="%s", "Chromium";v="%s"`, major, major))
	req.Header.Set("Sec-CH-UA-Mobile", "?0")
	req.Header.Set("Accept", "*/*")
	req.Header.Set("Sec-Fetch-Site", "none")
	req.Header.Set("Sec-Fetch-Mode", "cors")
	req.Header.Set("Sec-Fetch-Dest", "empty")
	res, err := c.httpClient().Do(req)
	if err != nil {
		return nil, time.Time{}, err
	}
	defer res.Body.Close()
	if res.StatusCode != http.StatusOK {
		var serverTime time.Time
		if res.StatusCode == http.StatusForbidden {
			serverTime, _ = http.ParseTime(res.Header.Get("Date"))
		}
		return nil, serverTime, fmt.Errorf("Edge voices HTTP %d", res.StatusCode)
	}
	var rows []struct{ ShortName, Gender, Locale, FriendlyName string }
	if err := json.NewDecoder(io.LimitReader(res.Body, 4<<20)).Decode(&rows); err != nil {
		return nil, time.Time{}, err
	}
	result := []Voice{}
	for _, r := range rows {
		if !matchesLocale(r.Locale, locale) {
			continue
		}
		v := Voice{ID: r.ShortName, Name: r.FriendlyName, Gender: r.Gender, Locale: r.Locale}
		for _, preset := range voices {
			if preset.ID == v.ID {
				v = preset
				break
			}
		}
		result = append(result, v)
	}
	return result, time.Time{}, nil
}
