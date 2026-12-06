package edgetts

import (
	"bytes"
	"encoding/xml"
	"fmt"
	"regexp"
	"slices"
	"strings"
)

var (
	heading      = regexp.MustCompile(`(?m)^ {0,3}(?:#{1,6}[ \t]+|>[ \t]*|[-*+][ \t]+|\d+\.[ \t]+)`)
	markdownLink = regexp.MustCompile(`!?\[([^\]]*)\]\([^)]+\)`)
	webLink      = regexp.MustCompile(`https?://[^\s）。，；！？<>]+`)
)

func CleanMarkdown(s string) string {
	var cleaned strings.Builder
	var fence byte
	var width int
	for _, line := range strings.Split(strings.ReplaceAll(s, "\r\n", "\n"), "\n") {
		trimmed := strings.TrimLeft(line, " ")
		if len(line)-len(trimmed) <= 3 && len(trimmed) > 0 && (trimmed[0] == '`' || trimmed[0] == '~') {
			marker := trimmed[0]
			run := len(trimmed) - len(strings.TrimLeft(trimmed, string(marker)))
			switch {
			case fence == 0 && run >= 3:
				fence, width = marker, run
				cleaned.WriteByte('\n')
				continue
			case fence == marker && run >= width && strings.TrimSpace(trimmed[run:]) == "":
				fence = 0
				continue
			}
		}
		if fence == 0 {
			cleaned.WriteString(line)
			cleaned.WriteByte('\n')
		}
	}
	s = cleaned.String()
	s = heading.ReplaceAllString(s, "")
	s = markdownLink.ReplaceAllString(s, "$1")
	s = webLink.ReplaceAllString(s, "链接")
	return strings.TrimSpace(strings.NewReplacer("**", "", "__", "", "~~", "", "`", "").Replace(s))
}
func xmlText(text string) string {
	var out bytes.Buffer
	_ = xml.EscapeText(&out, []byte(text))
	return out.String()
}
func SSML(text, voice, rate, pitch, style string) string {
	var content strings.Builder
	lines := strings.Split(strings.ReplaceAll(text, "\r\n", "\n"), "\n")
	if style == "document" {
		lines = slices.DeleteFunc(lines, func(line string) bool { return strings.TrimSpace(line) == "" })
	}
	for i, line := range lines {
		if i > 0 {
			switch style {
			case "poetry", "document":
				content.WriteByte('\n')
			default:
				content.WriteByte(' ')
			}
		}
		content.WriteString(xmlText(line))
	}
	locale := "en-US"
	parts := strings.Split(voice, "-")
	if len(parts) >= 2 {
		locale = parts[0] + "-" + parts[1]
	}
	return fmt.Sprintf(`<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" xml:lang="%s"><voice name="%s"><prosody pitch="%s" rate="%s" volume="+0%%">%s</prosody></voice></speak>`, xmlText(locale), xmlText(voice), xmlText(pitch), xmlText(rate), content.String())
}
func Split(text string) []string {
	runes := []rune(strings.ReplaceAll(text, "\r\n", "\n"))
	result := []string{}
	for len(runes) > 0 {
		stop := min(len(runes), 300)
		for i := stop - 1; i >= 150 && len(runes) > 300; i-- {
			if strings.ContainsRune("。！？；.!?;\n", runes[i]) {
				stop = i + 1
				break
			}
		}
		if chunk := strings.TrimSpace(string(runes[:stop])); chunk != "" {
			result = append(result, chunk)
		}
		runes = runes[stop:]
	}
	return result
}
