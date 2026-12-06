package proto

const (
	ToolMusicSearch   = "music.search"
	ToolMusicDownload = "music.download"
	ToolMusicPlay     = "music.play"
	ToolMusicControl  = "music.control"
	ToolTTSSpeak      = "tts.speak"
	ToolTTSControl    = "tts.control"
	ToolTTSVoices     = "tts.voices"
)

const AudioPrompt = "音乐点播或下载优先传含歌手与歌名的 keyword。用 music_search 选曲时，选择歌手一致且 is_original: true、version_tag: original 的结果。用户明确要求现场、翻唱、DJ 或伴奏时，选择对应 version_tag。省略 quality 可自动跨源优先解析完整无损音频，并按音质回退。只有用户明确指定音质时才传 quality。朗读节点本地长文档时，直接把路径传给 tts_speak 的 file_path，避免先用 fs_read 将全文读入上下文。背诵古诗时使用 style_preset=poetry，可使用云健、晓晓或设备默认音色。"

var AudioResource = MCPResource{URI: "ghosthand://device/audio", Name: "音频与朗读状态", MIMEType: "application/json"}

const audioQuality = `"quality":{"type":"string","enum":["128k","192k","320k","flac","hires","atmos","atmos_plus","master"],"default":"flac"}`
const audioSelector = `"track_id":{"type":"string","maxLength":128},"keyword":{"type":"string","maxLength":200}`
const audioSongSelector = `"platform":{"type":"string","maxLength":40},"song_id":{"type":"string","maxLength":128},"title":{"type":"string","maxLength":200},"artist":{"type":"string","maxLength":200}`
const audioVolume = `"volume_pct":{"type":"integer","minimum":0,"maximum":100}`
const audioMarquee = `"marquee_mode":{"type":"string","enum":["flash_then_banner","full","banner_only","silent"]}`

var AudioTools = []MCPTool{
	{ToolMusicSearch, "搜索音乐并返回 track_id 和版本。按歌手匹配及 is_original 选择原版，用户指定特殊版本时按 version_tag 选曲。", toolSchema(`"keyword":{"type":"string","minLength":1,"maxLength":200},"platform":{"type":"string","maxLength":40,"default":"all"},"page":{"type":"integer","minimum":1,"maximum":20,"default":1},"limit":{"type":"integer","minimum":1,"maximum":30,"default":10}`, `"keyword"`), "read_only"},
	{ToolMusicDownload, "按关键词或曲目 ID 保存完整歌曲到设备，可同时下载歌词。关键词默认挑选原版，音质默认跨源优先无损。", toolSchema(audioSelector+","+audioSongSelector+","+audioQuality+`,"save_dir":{"type":"string","maxLength":512},"filename":{"type":"string","maxLength":200},"include_lyric":{"type":"boolean"},"overwrite":{"type":"boolean"}`, ""), "interactive"},
	{ToolMusicPlay, "播放本地文件、曲目 ID 或关键词。关键词默认挑选原版，音质默认跨源优先无损。", toolSchema(audioSelector+","+audioSongSelector+","+audioQuality+","+audioVolume+","+audioMarquee+`,"path":{"type":"string","maxLength":512},"show_lyric":{"type":"boolean","default":true},"save_local":{"type":"boolean"}`, ""), "interactive"},
	{ToolMusicControl, "查询或控制音乐播放、音量和跑马灯。", toolSchema(`"action":{"type":"string","enum":["status","pause","resume","stop","seek","volume","marquee"]},"position_ms":{"type":"integer","minimum":0,"maximum":86400000},`+audioVolume+","+audioMarquee, `"action"`), "interactive"},
	{ToolTTSSpeak, "朗读文本、设备上的文档或剪贴板。古诗使用 poetry 样式。", toolSchema(`"text":{"type":"string","maxLength":50000},"file_path":{"type":"string","maxLength":512},"from_clipboard":{"type":"boolean"},"title":{"type":"string","maxLength":120},"voice":{"type":"string","maxLength":80},"rate":{"type":"string","maxLength":16},"pitch":{"type":"string","maxLength":16},"style_preset":{"type":"string","enum":["default","poetry","document","news"]},"clean_markdown":{"type":"boolean","default":true},"music_policy":{"type":"string","enum":["pause","duck","keep"]},"save_audio_path":{"type":"string","maxLength":512},`+audioVolume+","+audioMarquee, ""), "interactive"},
	{ToolTTSControl, "查询或控制朗读、切换段落、调整音量和跑马灯。", toolSchema(`"action":{"type":"string","enum":["status","pause","resume","stop","next_chunk","prev_chunk","volume","marquee"]},`+audioVolume+","+audioMarquee, `"action"`), "interactive"},
	{ToolTTSVoices, "查询当前设备默认朗读音色、语速和可用音色。", toolSchema(`"locale":{"type":"string","maxLength":24,"default":"zh-CN"}`, ""), "read_only"},
}

func IsAudioTool(name string) bool {
	for _, tool := range AudioTools {
		if tool.Name == name {
			return true
		}
	}
	return false
}
