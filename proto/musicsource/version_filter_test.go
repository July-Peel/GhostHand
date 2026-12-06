package musicsource

import (
	"context"
	"net/http"
	"testing"
)

func TestKeywordIntent(t *testing.T) {
	for _, query := range []string{"胡歌-忘记时间", "胡歌 - 忘记时间", "胡歌—忘记时间", "胡歌《忘记时间》"} {
		got := parseQueryIntent(query)
		if got.WantArtist != "胡歌" || got.WantTitle != "忘记时间" || got.specialVersion() {
			t.Errorf("%s parsed as %+v", query, got)
		}
	}
	for _, name := range []string{"Alive", "Deliver", "Discover", "Recover", "Olive"} {
		if track := tagTrack(Track{Title: name, Artist: "DJ Snake"}); !track.IsOriginal {
			t.Errorf("ordinary English word or DJ stage name misclassified: %s", name)
		}
	}
}

func TestFindOriginalTracksFiltersVersionsAndArtists(t *testing.T) {
	r := &Registry{network: Network{catalogTransport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
		data := "{}"
		switch req.URL.Hostname() {
		case "music.163.com":
			data = `{"result":{"songs":[
				{"id":"inst","name":"春三月 (伴奏)","artist":"司南","dt":224000},
				{"id":"coversinger","name":"忘记时间","artist":"池澜","dt":272000},
				{"id":"covercredit","name":"忘记时间 (Cover 胡歌)","artist":"RyaVocal","dt":272000},
				{"id":"dj","name":"春三月 (DJ版)","artist":"司南","dt":220000},
				{"id":"spring","name":"春三月","artist":"司南","dt":224000},
				{"id":"studio","name":"忘記時間","artist":"胡歌","dt":272000}
			]}}`
		case "jadeite.migu.cn":
			data = `{"songs":[{"copyrightId":"djheap","name":"春三月","artist":"司南","albumName":"春三月 (DJheap九天版)","duration":218}]}`
		case "search.kuwo.cn":
			data = `{"abslist":[
				{"MUSICRID":"MUSIC_short","SONGNAME":"忘记时间","ARTIST":"胡歌","ALBUM":"国剧盛典现场","DURATION":"90"},
				{"MUSICRID":"MUSIC_studio","SONGNAME":"忘记时间（《仙剑奇侠传三》电视剧片尾曲）","ARTIST":"胡歌","DURATION":"272"}
			]}`
		}
		return catalogResponse(http.StatusOK, data), nil
	})}}
	for _, tt := range []struct {
		keyword, version string
		count            int
	}{
		{"司南 春三月", "original", 1},
		{"春三月 司南", "original", 1},
		{"胡歌-忘记时间", "original", 2},
		{"胡歌 忘记时间", "original", 2},
		{"不存在的歌手 忘记时间", "", 0},
		{"司南 春三月 DJ版", "remix", 2},
		{"司南 春三月 伴奏", "instrumental", 1},
		{"胡歌 忘记时间 live", "live", 1},
	} {
		t.Run(tt.keyword, func(t *testing.T) {
			found := r.FindOriginalTracks(context.Background(), tt.keyword, "flac", 3)
			if len(found) != tt.count {
				t.Fatalf("got %+v, want %d records", found, tt.count)
			}
			for _, track := range found {
				if track.VersionTag != tt.version || track.IsOriginal != (tt.version == "original") {
					t.Errorf("unexpected version: %+v", track)
				}
			}
		})
	}
}

func TestMatchesRequiresSameRecordingVersion(t *testing.T) {
	original := Track{Title: "春三月", Artist: "司南", DurationMS: 224_000}
	for _, alternate := range []Track{
		{Title: "春三月 (伴奏)", Artist: "司南", DurationMS: 224_000},
		{Title: "春三月", Artist: "司南", Album: "春三月 (DJheap九天版)", DurationMS: 218_000},
		{Title: "春三月", Artist: "司南", Info: map[string]any{"subTitle": "现场"}, DurationMS: 224_000},
		{Title: "春三月", Artist: "其他歌手", DurationMS: 224_000},
		{Title: "春三月", Artist: "司南", DurationMS: 80_000},
	} {
		if Matches(original, alternate) {
			t.Errorf("mismatched alternate accepted: %+v", alternate)
		}
	}
	if !Matches(Track{Title: "忘记时间", Artist: "胡歌 / 合作者", DurationMS: 272_000},
		Track{Title: "忘記時間（電視劇片尾曲）", Artist: "胡 歌、另一位", DurationMS: 285_000}) {
		t.Fatal("original recording with a translated subtitle and shared artist did not match")
	}
}

func TestArtistMatchesMixedScriptStageNames(t *testing.T) {
	for _, tt := range []struct {
		want, actual string
		match        bool
	}{
		{"邓紫棋", "G.E.M.邓紫棋", true},
		{"G.E.M.", "G.E.M.邓紫棋", true},
		{"袁娅维", "Tia袁娅维", true},
		{"热狗", "MC HotDog热狗", true},
		{"黄丽玲", "A-Lin黄丽玲", true},
		{"周深", "周深 Charlie", true},
		{"GAI", "GAI周延", true},
		{"邓紫棋", "周杰伦", false},
		{"A", "A妹", false},
		{"2024", "胡歌2024", false},
	} {
		if got := artistMatches(tt.want, tt.actual); got != tt.match {
			t.Errorf("artistMatches(%q, %q) = %v, want %v", tt.want, tt.actual, got, tt.match)
		}
	}
}
