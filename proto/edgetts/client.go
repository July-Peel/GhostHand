package edgetts

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode"
	"unicode/utf8"

	"ghosthand/proto"
	"ghosthand/proto/internal/httppool"
	"github.com/coder/websocket"
)

type Chunk struct {
	Audio      []byte                `json:"audio"`
	Subtitles  []proto.AudioSubtitle `json:"subtitles"`
	DurationMS int64                 `json:"duration_ms"`
	Voice      string                `json:"voice,omitempty"`
	ConfigKey  string                `json:"-"`
}
type Client struct {
	Config      proto.TTSConfigSyncPayload
	ClockOffset time.Duration
}

// Clock corrections are shared by all chunks for the same endpoint.
var clockOffsets sync.Map

func (c Client) offset() time.Duration {
	if stored, ok := clockOffsets.Load(c.Config.EdgeEndpoint); ok {
		return time.Duration(stored.(*atomic.Int64).Load())
	}
	return c.ClockOffset
}

func (c Client) correctClock(serverTime time.Time) Client {
	c.ClockOffset = time.Until(serverTime)
	stored, _ := clockOffsets.LoadOrStore(c.Config.EdgeEndpoint, &atomic.Int64{})
	stored.(*atomic.Int64).Store(int64(c.ClockOffset))
	return c
}

func (c Client) signature(at time.Time) string {
	seconds := at.Add(c.offset()).Unix() + 11644473600
	ticks := (seconds - seconds%300) * 10000000
	data := []byte(strconv.FormatInt(ticks, 10) + c.Config.EdgeClientToken)
	if strings.HasPrefix(c.Config.EdgeSecGECVer, "1-") {
		return strings.ToUpper(proto.SHA256(data))
	}
	if len(data) < 7 {
		return ""
	}
	return signatureV2(data)
}
func randomID() string {
	var b [16]byte
	_, _ = rand.Read(b[:])
	b[6] = (b[6] & 15) | 0x40
	b[8] = (b[8] & 63) | 0x80
	return hex.EncodeToString(b[:])
}
func (c Client) headers() http.Header {
	major, _, _ := strings.Cut(c.Config.EdgeChromiumVer, ".")
	h := make(http.Header)
	h.Set("User-Agent", fmt.Sprintf("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/%s.0.0.0 Safari/537.36 Edg/%s.0.0.0", major, major))
	h.Set("Origin", "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold")
	h.Set("Accept-Language", "en-US,en;q=0.9")
	h.Set("Cache-Control", "no-cache")
	h.Set("Pragma", "no-cache")
	h.Set("Cookie", "muid="+strings.ToUpper(randomID())+";")
	return h
}

var ttsTransports httppool.Pool[string]

func CloseIdleConnections() { ttsTransports.CloseIdleConnections() }

func (c Client) httpClient() *http.Client {
	proxyURL := c.Config.ProxyURL
	t := ttsTransports.Get(proxyURL, func(t *http.Transport) {
		if proxyURL != "" {
			proxy, _ := url.Parse(proxyURL)
			t.Proxy = http.ProxyURL(proxy)
		}
	})
	return &http.Client{Transport: t}
}
func (c Client) Synthesize(ctx context.Context, text, style string) (Chunk, error) {
	if err := ValidateConfig(c.Config); err != nil {
		return Chunk{}, err
	}
	if strings.TrimSpace(text) == "" {
		return Chunk{}, errors.New("no text to synthesize")
	}
	ctx, cancel := context.WithTimeout(ctx, 25*time.Second)
	defer cancel()
	if c.Config.Provider != "edge_tts" {
		return c.proxy(ctx, text)
	}
	chunk, serverTime, status, err := c.edge(ctx, text, style)
	if err != nil && status == 403 && !serverTime.IsZero() {
		c = c.correctClock(serverTime)
		chunk, _, status, err = c.edge(ctx, text, style)
	}
	if err != nil && status != 403 && ctx.Err() == nil && strings.Contains(text, "\n") && (style == "poetry" || style == "document") {
		// Some Edge deployments only accept a single voice/prosody element.
		chunk, _, status, err = c.edge(ctx, text, "default")
	}
	if err != nil && status == 403 {
		return Chunk{}, fmt.Errorf("%s: Edge WebSocket HTTP 403: %w", proto.ErrTTSAuthFailed, err)
	}
	return chunk, err
}

func (c Client) edge(ctx context.Context, text, style string) (chunk Chunk, serverTime time.Time, status int, err error) {
	u, err := url.Parse(c.Config.EdgeEndpoint)
	if err != nil {
		return chunk, serverTime, 0, err
	}
	q := u.Query()
	q.Set("TrustedClientToken", c.Config.EdgeClientToken)
	q.Set("ConnectionId", randomID())
	q.Set("Sec-MS-GEC", c.signature(time.Now()))
	q.Set("Sec-MS-GEC-Version", c.Config.EdgeSecGECVer)
	u.RawQuery = q.Encode()
	conn, res, err := websocket.Dial(ctx, u.String(), &websocket.DialOptions{HTTPClient: c.httpClient(), HTTPHeader: c.headers()})
	if err != nil {
		var requestErr *url.Error
		if errors.As(err, &requestErr) {
			err = fmt.Errorf("%s: %w", requestErr.Op, requestErr.Err)
		}
		if res != nil {
			status = res.StatusCode
			serverTime, _ = http.ParseTime(res.Header.Get("Date"))
			if res.Body != nil {
				res.Body.Close()
			}
		}
		return chunk, serverTime, status, err
	}
	defer conn.CloseNow()
	conn.SetReadLimit(1 << 20)
	write := func(path, headers, body string) error {
		timestamp := time.Now().Add(c.offset()).UTC().Format("Mon Jan 02 2006 15:04:05 GMT+0000 (Coordinated Universal Time)")
		return conn.Write(ctx, websocket.MessageText, []byte("X-Timestamp:"+timestamp+"\r\n"+headers+"Path:"+path+"\r\n\r\n"+body))
	}
	const config = `{"context":{"synthesis":{"audio":{"metadataoptions":{"sentenceBoundaryEnabled":"true","wordBoundaryEnabled":"true"},"outputFormat":"audio-24khz-48kbitrate-mono-mp3"}}}}`
	if err = write("speech.config", "Content-Type:application/json; charset=utf-8\r\n", config); err != nil {
		return
	}
	if err = write("ssml", "X-RequestId:"+randomID()+"\r\nContent-Type:application/ssml+xml\r\n", SSML(text, c.Config.Voice, c.Config.Rate, c.Config.Pitch, style)); err != nil {
		return
	}
	var words, sentences []proto.AudioSubtitle
	for {
		var kind websocket.MessageType
		var data []byte
		kind, data, err = conn.Read(ctx)
		if err != nil {
			return
		}
		if kind == websocket.MessageBinary {
			if len(data) < 2 {
				continue
			}
			headerLength := int(binary.BigEndian.Uint16(data))
			if headerLength > len(data)-2 {
				continue
			}
			header := strings.ToLower(string(data[2 : 2+headerLength]))
			if strings.Contains(header, "path:audio") {
				if len(chunk.Audio)+len(data)-2-headerLength > 8<<20 {
					err = errors.New("speech audio exceeds buffer limit")
					return
				}
				chunk.Audio = append(chunk.Audio, data[headerLength+2:]...)
			}
			continue
		}
		header, body, _ := bytes.Cut(data, []byte("\r\n\r\n"))
		switch {
		case bytes.Contains(header, []byte("Path:audio.metadata")):
			var metadata struct {
				Metadata []struct {
					Type string
					Data struct {
						Offset, Duration int64
						Text             struct {
							Text string `json:"Text"`
						} `json:"text"`
					}
				}
			}
			if json.Unmarshal(body, &metadata) == nil {
				for _, m := range metadata.Metadata {
					cue := proto.AudioSubtitle{StartMS: m.Data.Offset / 10000, EndMS: (m.Data.Offset + m.Data.Duration) / 10000, Text: m.Data.Text.Text}
					if cue.Text == "" {
						continue
					}
					switch m.Type {
					case "SentenceBoundary":
						sentences = append(sentences, cue)
					case "WordBoundary":
						words = append(words, cue)
					}
				}
			}
		case bytes.Contains(header, []byte("Path:turn.end")):
			if len(chunk.Audio) == 0 {
				err = errors.New("Edge returned no audio")
				return
			}
			chunk.DurationMS = int64(len(chunk.Audio)) / 6
			chunk.Subtitles = sentences
			if len(sentences) == 0 {
				chunk.Subtitles = wordCues(words)
			}
			if len(chunk.Subtitles) == 0 {
				chunk.Subtitles = []proto.AudioSubtitle{{EndMS: chunk.DurationMS, Text: text}}
			}
			return
		}
	}
}

func wordCues(words []proto.AudioSubtitle) []proto.AudioSubtitle {
	result := []proto.AudioSubtitle{}
	for group := range slices.Chunk(words, 12) {
		var phrase strings.Builder
		for _, word := range group {
			head, _ := utf8.DecodeRuneInString(word.Text)
			if word.Text == "" {
				continue
			}
			if phrase.Len() > 0 && head < utf8.RuneSelf && !unicode.IsPunct(head) && !unicode.IsSpace(head) {
				phrase.WriteByte(' ')
			}
			phrase.WriteString(word.Text)
		}
		result = append(result, proto.AudioSubtitle{StartMS: group[0].StartMS, EndMS: group[len(group)-1].EndMS, Text: phrase.String()})
	}
	return result
}
func (c Client) proxy(ctx context.Context, text string) (Chunk, error) {
	parameters := map[string]any{"model": "tts-1", "input": text, "voice": c.Config.Voice, "response_format": "mp3"}
	if c.Config.Provider == "openai_compatible" {
		rate, _ := strconv.ParseFloat(strings.TrimSuffix(c.Config.Rate, "%"), 64)
		parameters["speed"] = max(0.25, min(4, 1+rate/100))
	} else {
		parameters["rate"], parameters["pitch"] = c.Config.Rate, c.Config.Pitch
	}
	payload, _ := json.Marshal(parameters)
	req, err := http.NewRequestWithContext(ctx, "POST", c.Config.EdgeEndpoint, bytes.NewReader(payload))
	if err != nil {
		return Chunk{}, err
	}
	req.Header.Set("Content-Type", "application/json")
	if c.Config.EdgeClientToken != "" && c.Config.EdgeClientToken != Defaults().EdgeClientToken {
		req.Header.Set("Authorization", "Bearer "+c.Config.EdgeClientToken)
	}
	res, err := c.httpClient().Do(req)
	if err != nil {
		return Chunk{}, err
	}
	defer res.Body.Close()
	if res.StatusCode != 200 {
		return Chunk{}, fmt.Errorf("speech proxy HTTP %d", res.StatusCode)
	}
	data, err := io.ReadAll(io.LimitReader(res.Body, 8<<20+1))
	if err != nil {
		return Chunk{}, err
	}
	if len(data) == 0 || len(data) > 8<<20 {
		return Chunk{}, errors.New("invalid speech proxy audio size")
	}
	duration := int64(len(data)) / 6
	return Chunk{Audio: data, DurationMS: duration, Subtitles: []proto.AudioSubtitle{{EndMS: duration, Text: text}}}, nil
}
