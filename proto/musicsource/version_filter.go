package musicsource

import (
	_ "embed"
	"regexp"
	"slices"
	"strings"
	"unicode"
)

type QueryIntent struct {
	Raw, CleanKeyword, WantArtist, WantTitle string
	Tokens                                   []string
	AllowCover, AllowRemix                   bool
	AllowInstrumental, AllowLive             bool
}

const (
	versionOriginal     = "original"
	versionCover        = "cover"
	versionInstrumental = "instrumental"
	versionRemix        = "remix"
	versionLive         = "live"
)

var versionMarkers = []struct {
	tag     string
	markers []string
}{
	{versionCover, strings.Fields("翻唱 原唱 翻自 致敬 女声版 男声版 烟嗓版 弹唱 模仿 cover")},
	{versionInstrumental, append(strings.Fields("伴奏 消音 纯音乐 钢琴版 吉他版 古筝版 笛子版 八音盒 翻奏 ktv版 ktv instrumental karaoke bgm"), "off vocal")},
	{versionRemix, append(strings.Fields("dj版 djheap dj舞曲 dj remix 慢摇 电音版 电音 加快 加速版 加速 降调 升调 slowed 0.8x 0.9x 1.1x 1.2x 3d环绕 串烧 合集 高潮版 剪辑版 片段 铃声 试听"), "speed up", "sped up")},
	{versionLive, strings.Fields("现场版 现场 演唱会 音乐节 国剧盛典 盛典 晚会 巡演 live unplugged acoustic")},
}

var titleBrackets = regexp.MustCompile(`\([^()]*\)|（[^（）]*）|\[[^\[\]]*\]|【[^【】]*】`)
var titleSeparators = regexp.MustCompile(`[-_–—－]`)
var spacedTitleSeparator = regexp.MustCompile(`\s+[-_–—－]\s*|[-_–—－]\s+`)
var instrumentNames = strings.Fields("钢琴 吉他 古筝 笛子")

func asciiWord(c byte) bool {
	return c >= 'a' && c <= 'z' || c >= '0' && c <= '9'
}

func markerAt(text, marker string, start int) bool {
	end := start + len(marker)
	return (!asciiWord(marker[0]) || start == 0 || !asciiWord(text[start-1])) &&
		(!asciiWord(marker[len(marker)-1]) || end == len(text) || !asciiWord(text[end]))
}

func hasVersionMarker(text string, markers []string) bool {
	for _, marker := range markers {
		for offset := 0; offset < len(text); {
			index := strings.Index(text[offset:], marker)
			if index < 0 {
				break
			}
			index += offset
			if markerAt(text, marker, index) {
				return true
			}
			offset = index + len(marker)
		}
	}
	return false
}

func (intent *QueryIntent) allow(tag string) {
	switch tag {
	case versionCover:
		intent.AllowCover = true
	case versionInstrumental:
		intent.AllowInstrumental = true
	case versionRemix:
		intent.AllowRemix = true
	case versionLive:
		intent.AllowLive = true
	}
}

func (intent QueryIntent) allows(tag string) bool {
	switch tag {
	case versionCover:
		return intent.AllowCover
	case versionInstrumental:
		return intent.AllowInstrumental
	case versionRemix:
		return intent.AllowRemix
	case versionLive:
		return intent.AllowLive
	}
	return false
}

func (intent QueryIntent) specialVersion() bool {
	return intent.AllowCover || intent.AllowInstrumental || intent.AllowRemix || intent.AllowLive
}

func versionSuffix(text string, allowInstrumentNames bool) (suffix, tag string) {
	find := func(markers []string, version string) {
		for _, marker := range markers {
			for _, candidate := range []string{marker, marker + "版", marker + " 版"} {
				start := len(text) - len(candidate)
				if start > 0 && len(candidate) > len(suffix) && strings.HasSuffix(text, candidate) && markerAt(text, marker, start) {
					suffix, tag = candidate, version
				}
			}
		}
	}
	for _, version := range versionMarkers {
		find(version.markers, version.tag)
	}
	if allowInstrumentNames {
		find(instrumentNames, versionInstrumental)
	}
	return suffix, tag
}

func trimVersionSuffix(query string, intent *QueryIntent) string {
	for {
		end := strings.TrimRight(query, " \t)]）】》")
		suffix, tag := versionSuffix(normalizeHan(end), intent != nil)
		if suffix == "" {
			return query
		}
		// Count runes so simplified and traditional characters can differ in UTF-8 width.
		chars := []rune(end)
		cut := len(chars) - len([]rune(suffix))
		stem := strings.TrimRight(string(chars[:cut]), " \t(-—–_（[【")
		if stem == "" {
			return query
		}
		if intent != nil {
			intent.allow(tag)
		}
		query = stem
	}
}

func parseQueryIntent(keyword string) QueryIntent {
	intent := QueryIntent{Raw: strings.TrimSpace(keyword)}
	query := trimVersionSuffix(intent.Raw, &intent)
	if artist, title, ok := strings.Cut(query, "《"); ok {
		intent.WantArtist = strings.TrimSpace(artist)
		intent.WantTitle = strings.TrimSpace(strings.TrimSuffix(title, "》"))
	} else {
		parts := spacedTitleSeparator.Split(query, 2)
		if len(parts) == 1 && strings.ContainsFunc(query, func(r rune) bool { return unicode.Is(unicode.Han, r) }) {
			parts = titleSeparators.Split(query, 2)
		}
		if len(parts) == 2 && strings.TrimSpace(parts[0]) != "" && strings.TrimSpace(parts[1]) != "" {
			intent.WantArtist, intent.WantTitle = strings.TrimSpace(parts[0]), strings.TrimSpace(parts[1])
		}
	}
	clean := catalogKeyword(query)
	if intent.WantArtist != "" && intent.WantTitle != "" {
		clean = intent.WantArtist + " " + intent.WantTitle
	}
	intent.Tokens = strings.Fields(clean)
	intent.CleanKeyword = strings.Join(intent.Tokens, " ")
	return intent
}

func catalogKeyword(query string) string {
	return strings.Join(strings.Fields(strings.NewReplacer("《", " ", "》", " ").Replace(titleSeparators.ReplaceAllString(query, " "))), " ")
}

func artistSeparator(r rune) bool { return strings.ContainsRune("、/&＆,，;；", r) }

func classifyTrackVersion(t Track) string {
	meta, _ := t.Info["meta"].(map[string]any)
	// A DJ prefix in a performer name describes the performer. Version
	// markers in the title, album or subtitle still apply.
	performers := strings.FieldsFunc(normalizeHan(t.Artist), artistSeparator)
	for i, name := range performers {
		name = strings.TrimSpace(name)
		if strings.HasPrefix(name, "dj") && (len(name) == 2 || !asciiWord(name[2])) &&
			!strings.HasPrefix(name, "dj版") && !strings.HasPrefix(name, "dj舞曲") {
			name = name[2:]
		}
		performers[i] = name
	}
	artist := strings.Join(performers, " ")
	text := normalizeHan(strings.Join([]string{t.Title, t.Album, field(t.Info, "subtitle", "subTitle", "SUBTITLE"), field(meta, "subtitle", "subTitle", "SUBTITLE")}, " "))
	for _, version := range versionMarkers {
		if hasVersionMarker(text, version.markers) || hasVersionMarker(artist, version.markers) {
			return version.tag
		}
	}
	return versionOriginal
}

func tagTrack(t Track) Track {
	t.VersionTag = classifyTrackVersion(t)
	t.IsOriginal = t.VersionTag == versionOriginal
	return t
}

func coreTitle(title string) string {
	trimmed := strings.TrimSpace(titleBrackets.ReplaceAllString(title, ""))
	stem := titleIdentity(trimVersionSuffix(trimmed, nil))
	if stem == "" {
		return titleIdentity(title)
	}
	return stem
}

func artists(value string) []string {
	value = strings.NewReplacer("（", "/", "(", "/", "）", "/", ")", "/").Replace(value)
	parts := strings.FieldsFunc(value, artistSeparator)
	names := make([]string, 0, len(parts))
	add := func(name string) {
		if name != "" && !slices.Contains(names, name) {
			names = append(names, name)
		}
	}
	for _, part := range parts {
		name := titleIdentity(part)
		if name == "" {
			continue
		}
		add(name)
		// Split mixed-script stage names such as "G.E.M.邓紫棋" or "周深 Charlie"
		// into safe Han and Latin aliases without matching single characters or pure numbers.
		var han, other []rune
		otherLetters := 0
		for _, r := range name {
			if unicode.Is(unicode.Han, r) {
				han = append(han, r)
			} else {
				other = append(other, r)
				if unicode.IsLetter(r) {
					otherLetters++
				}
			}
		}
		if len(han) > 0 && len(other) > 0 {
			if len(han) >= 2 {
				add(string(han))
			}
			if otherLetters >= 2 {
				add(string(other))
			}
		}
	}
	return names
}

func artistMatches(want, actual string) bool {
	names := artists(actual)
	return slices.ContainsFunc(artists(want), func(name string) bool { return slices.Contains(names, name) })
}

func titleIdentity(s string) string { return identity(normalizeHan(s)) }

// Infer whitespace-separated artist/title queries using catalog titles. A
// matching artist is stronger evidence than an unrelated track with a shared
// word in its title.
func inferSongQuery(intent QueryIntent, candidates []Track) QueryIntent {
	if intent.WantArtist != "" || intent.WantTitle != "" || len(intent.Tokens) < 2 {
		return intent
	}
	whole := titleIdentity(intent.CleanKeyword)
	byTitle := make(map[string][]string)
	for _, track := range candidates {
		key := coreTitle(track.Title)
		byTitle[key] = append(byTitle[key], track.Artist)
	}
	exactTitle := len(byTitle[whole]) > 0
	bestLength := 0
	for i := 1; i < len(intent.Tokens); i++ {
		left, right := strings.Join(intent.Tokens[:i], " "), strings.Join(intent.Tokens[i:], " ")
		for _, pair := range [][2]string{{left, right}, {right, left}} {
			key := titleIdentity(pair[1])
			if key == "" {
				continue
			}
			for _, artist := range byTitle[key] {
				matchesArtist := artistMatches(pair[0], artist)
				if exactTitle && !matchesArtist {
					continue
				}
				length := len(key)
				if matchesArtist {
					length += len(whole)
				}
				if length > bestLength {
					bestLength = length
					intent.WantArtist, intent.WantTitle = pair[0], pair[1]
				}
			}
		}
	}
	return intent
}

//go:embed han_variants.txt
var hanVariantsData string

var hanVariants = func() map[rune]rune {
	variants := make(map[rune]rune)
	for _, line := range strings.Split(hanVariantsData, "\n") {
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		pairs := []rune(line)
		for i := 0; i+1 < len(pairs); i += 2 {
			variants[pairs[i]] = pairs[i+1]
		}
	}
	return variants
}()

func normalizeHan(s string) string {
	return strings.Map(func(r rune) rune {
		if simple, ok := hanVariants[r]; ok {
			return simple
		}
		return unicode.ToLower(r)
	}, s)
}
