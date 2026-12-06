package musicsource

import (
	"errors"
	"regexp"
	"strings"
	"unicode/utf8"

	"ghosthand/proto"
	"github.com/dop251/goja"
)

type Metadata struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	Version     string `json:"version"`
	Author      string `json:"author"`
	Homepage    string `json:"homepage"`
	Repository  string `json:"repository"`
	UpdateURL   string `json:"update_url"`
}

var tags = regexp.MustCompile("(?m)^\\s*\\*?\\s*@([\\w_]+)[ \\t]+([^\\r\\n]*)")
var strictDirective = regexp.MustCompile(`^(?:"use strict"|'use strict')(?:[ \t]*;|[ \t]*\r?\n)`)

func ParseMetadata(script string) Metadata {
	script = strings.TrimSpace(strings.TrimPrefix(script, "\ufeff"))
	marks := map[string]string{}
	for script != "" {
		switch {
		case strings.HasPrefix(script, "//") || strings.HasPrefix(script, "#!"):
			_, script, _ = strings.Cut(script, "\n")
		case strings.HasPrefix(script, "/*"):
			header, rest, found := strings.Cut(script[2:], "*/")
			if !found {
				return Metadata{}
			}
			script = rest
			for _, m := range tags.FindAllStringSubmatch(strings.TrimLeft(header, "*!"), -1) {
				key := strings.ToLower(m[1])
				if key == "updateurl" {
					key = "update_url"
				}
				if _, ok := marks[key]; !ok {
					marks[key] = strings.TrimSpace(m[2])
				}
			}
		default:
			n := strictDirective.FindStringIndex(script)
			if n == nil {
				script = ""
			} else {
				script = script[n[1]:]
			}
		}
		script = strings.TrimSpace(script)
	}
	return Metadata{marks["name"], marks["description"], marks["version"], marks["author"], marks["homepage"], marks["repository"], marks["update_url"]}
}

func CheckScript(script string) error {
	if len(script) > proto.MaxMusicScript || !utf8.ValidString(script) || strings.TrimSpace(script) == "" {
		return errors.New("script must be non-empty valid UTF-8 and at most 1 MiB")
	}
	return nil
}

func compile(script string) (*goja.Program, error) {
	if err := CheckScript(script); err != nil {
		return nil, err
	}
	return goja.Compile("music-source.js", script, false)
}

var qualities = []string{"128k", "192k", "320k", "flac", "hires", "atmos", "atmos_plus", "master"}

func Quality(s string) string {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "standard", "128k":
		return "128k"
	case "hq", "320k":
		return "320k"
	case "192k":
		return "192k"
	case "flac", "sq":
		return "flac"
	case "hires", "flac24bit", "24bit", "hr":
		return "hires"
	case "atmos":
		return "atmos"
	case "atmos_plus":
		return "atmos_plus"
	case "master", "jymaster":
		return "master"
	}
	return ""
}

func QualityFallback(requested string, declared []string) []string {
	tiers := map[string][]string{
		"master":     {"master", "atmos_plus", "atmos", "hires", "flac", "320k", "192k", "128k"},
		"atmos_plus": {"atmos_plus", "atmos", "hires", "flac", "320k", "192k", "128k"},
		"atmos":      {"atmos", "hires", "flac", "320k", "192k", "128k"},
		"hires":      {"hires", "flac", "320k", "192k", "128k"},
		"flac":       {"flac", "320k", "192k", "128k"},
		"320k":       {"320k", "192k", "128k"},
		"192k":       {"192k", "128k"},
		"128k":       {"128k"},
	}
	if len(declared) == 0 {
		declared = qualities
	}
	order := tiers[Quality(requested)]
	if order == nil {
		order = tiers["320k"]
	}
	var list []string
	for _, tier := range order {
		for _, alias := range declared {
			if Quality(alias) == tier {
				list = append(list, alias)
			}
		}
	}
	return list
}
