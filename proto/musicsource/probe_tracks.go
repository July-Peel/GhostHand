package musicsource

// Search for recordings of Beethoven's public-domain composition when the fixed recording is unavailable.
const publicProbeQuery = "贝多芬 致爱丽丝"
const referenceProbeQuery = "周杰伦 晴天"

type probeSpec struct {
	Query, Name, Singer, AlbumName string
	DurationMS                     int64
	Fields                         map[string]any
}

func sunnyDayProbe(fields map[string]any) probeSpec {
	return probeSpec{referenceProbeQuery, "晴天", "周杰伦", "叶惠美", 269000, fields}
}

var probeSpecs = map[string]probeSpec{
	"wy": {"陈奕迅 十年", "十年", "陈奕迅", "黑白灰", 205423, map[string]any{"id": "66842", "albumId": "6548"}},
	"tx": sunnyDayProbe(map[string]any{"mid": "0039MnYb0qxYhV", "songId": "97773", "strMediaMid": "003Qui1q2u1Zho", "albumId": "8220", "albumMid": "000MkMni19ClKG"}),
	"kg": sunnyDayProbe(map[string]any{"hash": "B3A52A7A958BF0AED0EBFBA2E9A818B7", "albumId": "966846", "audioId": "20505418"}),
	"kw": sunnyDayProbe(map[string]any{"rid": "228908"}),
	"mg": sunnyDayProbe(map[string]any{"copyrightId": "60054701923", "songId": "3790007", "albumId": "8592"}),
}

func referenceTrack(platform string) (Track, bool) {
	spec, ok := probeSpecs[platform]
	if !ok {
		return Track{}, false
	}
	fields := map[string]any{"name": spec.Name, "singer": spec.Singer, "albumName": spec.AlbumName, "duration_ms": spec.DurationMS}
	for name, value := range spec.Fields {
		fields[name] = value
	}
	return NewTrack(platform, fields)
}
