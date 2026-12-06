package musicsource

// Search for recordings of Beethoven's public-domain composition when the fixed recording is unavailable.
const publicProbeQuery = "贝多芬 致爱丽丝"
const referenceProbeQuery = "周杰伦 晴天"

// The studio recording of 晴天 on each built-in catalog. Its fixed ID lets
// validation report audio resolution and catalog search separately.
var probeIDs = map[string]map[string]any{
	"wy": {"id": "186016"},
	"tx": {"mid": "0039MnYb0qxYhV", "songId": "97773", "strMediaMid": "003Qui1q2u1Zho"},
	"kg": {"hash": "B3A52A7A958BF0AED0EBFBA2E9A818B7", "albumId": "966846", "audioId": "20505418"},
	"kw": {"rid": "228908"},
	"mg": {"copyrightId": "60054701923", "songId": "3790007"},
}

func referenceTrack(platform string) (Track, bool) {
	ids, ok := probeIDs[platform]
	if !ok {
		return Track{}, false
	}
	fields := map[string]any{"name": "晴天", "singer": "周杰伦", "albumName": "叶惠美", "duration": 269}
	for name, value := range ids {
		fields[name] = value
	}
	return NewTrack(platform, fields)
}
