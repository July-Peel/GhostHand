package edgetts

import (
	"context"
	"encoding/binary"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"ghosthand/proto"
	"github.com/coder/websocket"
)

func TestVoicesAliasAndConfigValidation(t *testing.T) {
	zhAll := Voices("zh")
	if len(zhAll) != 8 {
		t.Fatalf("Voices(zh) count = %d, want 8 (including zh-HK)", len(zhAll))
	}
	if VoiceID("云健") != "zh-CN-YunjianNeural" || VoiceName("zh-CN-YunjianNeural") != "云健" {
		t.Fatalf("voice alias resolution failed")
	}
	cfg := Defaults()
	if err := ValidateConfig(cfg); err != nil {
		t.Fatalf("Defaults() should be valid: %v", err)
	}
	cfg.ProxyURL = "ftp://invalid"
	if err := ValidateConfig(cfg); err == nil {
		t.Fatalf("expected invalid proxy URL error")
	}
}

func TestSSMLMarkdownSplitAndWordCues(t *testing.T) {
	cleaned := CleanMarkdown("# 标题\n\n**加粗** [链接文字](https://example.com) https://a.b/c\n```go\nfmt.Println()\n```")
	if strings.Contains(cleaned, "#") || strings.Contains(cleaned, "**") || strings.Contains(cleaned, "fmt.Println") || !strings.Contains(cleaned, "链接文字") {
		t.Fatalf("unexpected CleanMarkdown output: %q", cleaned)
	}

	poetry := SSML("床前明月光\n疑是地上霜 & <寒>", "zh-CN-YunjianNeural", "-8%", "+0Hz", "poetry")
	if !strings.Contains(poetry, `<break time="450ms"/>`) || !strings.Contains(poetry, `&amp; &lt;寒&gt;`) {
		t.Fatalf("unexpected poetry SSML: %s", poetry)
	}

	doc := SSML("第一段\n\n\n第二段", "zh-CN-XiaoxiaoNeural", "+0%", "+0Hz", "document")
	if strings.Count(doc, `<break time="600ms"/>`) != 1 {
		t.Fatalf("expected single 600ms break across blank lines, got: %s", doc)
	}

	longText := strings.Repeat("床前明月光，疑是地上霜。", 40)
	chunks := Split(longText)
	if len(chunks) < 2 {
		t.Fatalf("expected multiple chunks, got %d", len(chunks))
	}
	for i, c := range chunks {
		if n := len([]rune(c)); n == 0 || n > 300 {
			t.Fatalf("chunk %d length %d out of bounds", i, n)
		}
	}

	cues := wordCues([]proto.AudioSubtitle{
		{StartMS: 0, EndMS: 200, Text: "hello"},
		{StartMS: 200, EndMS: 300, Text: ","},
		{StartMS: 300, EndMS: 500, Text: "world"},
		{StartMS: 500, EndMS: 600, Text: "!"},
	})
	if len(cues) != 1 || cues[0].Text != "hello, world!" {
		t.Fatalf("unexpected wordCues spacing: %+v", cues)
	}
}

func TestSignatureClockOffset(t *testing.T) {
	base := time.Date(2026, 12, 2, 12, 0, 0, 0, time.UTC)
	c1 := Client{Config: Defaults()}
	c2 := Client{Config: Defaults(), ClockOffset: 10 * time.Minute}
	if c1.signature(base) == c2.signature(base) {
		t.Fatalf("expected ClockOffset to alter Sec-MS-GEC signature")
	}
	if c1.signature(base.Add(10*time.Minute)) != c2.signature(base) {
		t.Fatalf("expected ClockOffset signature to match shifted wall clock")
	}
}

func TestSynthesizeClockRetryAndPipeline(t *testing.T) {
	var attempts atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if attempts.Add(1) == 1 {
			w.Header().Set("Date", time.Now().UTC().Format(http.TimeFormat))
			w.WriteHeader(http.StatusForbidden)
			return
		}
		conn, err := websocket.Accept(w, r, &websocket.AcceptOptions{InsecureSkipVerify: true})
		if err != nil {
			return
		}
		defer conn.CloseNow()
		ctx := r.Context()
		// Read speech.config and ssml
		if _, _, err := conn.Read(ctx); err != nil {
			return
		}
		if _, _, err := conn.Read(ctx); err != nil {
			return
		}
		meta := "Path:audio.metadata\r\n\r\n" + `{"Metadata":[{"Type":"SentenceBoundary","Data":{"Offset":1000000,"Duration":20000000,"text":{"Text":"君不见，黄河之水天上来"}}}]}`
		_ = conn.Write(ctx, websocket.MessageText, []byte(meta))

		hdr := "Path:audio\r\nContent-Type:audio/mpeg\r\n"
		frame := make([]byte, 2+len(hdr)+64)
		binary.BigEndian.PutUint16(frame[:2], uint16(len(hdr)))
		copy(frame[2:], hdr)
		copy(frame[2+len(hdr):], []byte("ID3mockmp3"))
		_ = conn.Write(ctx, websocket.MessageBinary, frame)
		_ = conn.Write(ctx, websocket.MessageText, []byte("Path:turn.end\r\n\r\n"))
	}))
	defer srv.Close()

	cfg := Defaults()
	cfg.EdgeEndpoint = "wss" + strings.TrimPrefix(srv.URL, "http")
	// Use http/ws against local httptest server by invoking edge() directly via Client{Config}
	cfg.EdgeEndpoint = "ws" + strings.TrimPrefix(srv.URL, "http")
	client := Client{Config: cfg}
	chunk, serverTime, status, err := client.edge(context.Background(), "君不见", "default")
	if status != http.StatusForbidden || serverTime.IsZero() || err == nil {
		t.Fatalf("first attempt should fail with 403 + Date header, got status=%d time=%v err=%v", status, serverTime, err)
	}
	client.ClockOffset = time.Until(serverTime)
	chunk, _, status, err = client.edge(context.Background(), "君不见", "default")
	if err != nil || status != 0 || len(chunk.Audio) != 64 || len(chunk.Subtitles) != 1 || chunk.Subtitles[0].Text != "君不见，黄河之水天上来" {
		t.Fatalf("second attempt failed: chunk=%+v status=%d err=%v", chunk, status, err)
	}

	// Test 2-concurrency Pipeline pre-buffering + Invalidate.
	var synthCalls atomic.Int32
	pipe := NewPipeline(context.Background(), []string{"第一段", "第二段", "第三段"}, func(_ context.Context, text string) (Chunk, error) {
		n := synthCalls.Add(1)
		return Chunk{Audio: []byte(text), DurationMS: int64(n * 100)}, nil
	})
	defer pipe.Close()

	c0, err := pipe.Read(context.Background(), 0)
	if err != nil || string(c0.Audio) != "第一段" {
		t.Fatalf("pipeline Read(0) = %+v, err=%v", c0, err)
	}
	pipe.Invalidate(1)
	c1, err := pipe.Read(context.Background(), 1)
	if err != nil || string(c1.Audio) != "第二段" {
		t.Fatalf("pipeline Read(1) after Invalidate = %+v, err=%v", c1, err)
	}
}
