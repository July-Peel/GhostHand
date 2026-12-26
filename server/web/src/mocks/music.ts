import type { DevicePlaybackState, MusicCandidate, MusicDownloadJob, MusicQuality, MusicRequestResponse } from '../services/music'

const catalog: MusicCandidate[] = [
  {
    track_id: 'trk_wy_1436709403',
    platform: 'wy',
    song_id: '1436709403',
    title: '春三月',
    artist: '司南',
    album: '春三月',
    duration_ms: 232000,
    version_tag: 'original',
    is_original: true,
    qualities: [
      { quality: 'flac', verified: true },
      { quality: '320k', verified: true },
      { quality: '128k', verified: true },
    ],
    source_name: '默认无损源',
  },
  {
    track_id: 'trk_tx_003aAYrm3GE0Ac',
    platform: 'tx',
    song_id: '003aAYrm3GE0Ac',
    title: '春三月',
    artist: '司南',
    album: '春三月',
    duration_ms: 232500,
    version_tag: 'original',
    is_original: true,
    qualities: [
      { quality: 'hires', verified: false },
      { quality: 'flac', verified: true },
      { quality: '320k', verified: true },
    ],
    source_name: '备用源 B',
  },
  {
    track_id: 'trk_kg_dj9981',
    platform: 'kg',
    song_id: 'dj9981',
    title: '春三月 (DJ版)',
    artist: '司南',
    album: '热歌 DJ 精选',
    duration_ms: 205000,
    version_tag: 'dj',
    is_original: false,
    qualities: [{ quality: '320k', verified: false }],
    source_name: '默认无损源',
  },
  {
    track_id: 'trk_kw_882104',
    platform: 'kw',
    song_id: '882104',
    title: '春三月 (伴奏)',
    artist: '司南',
    album: '春三月',
    duration_ms: 232000,
    version_tag: 'accompaniment',
    is_original: false,
    qualities: [{ quality: 'flac', verified: false }],
    source_name: '备用源 B',
  },
  {
    track_id: 'trk_wy_25714321',
    platform: 'wy',
    song_id: '25714321',
    title: '忘记时间',
    artist: '胡歌',
    album: '仙剑奇侠传三 电视原声带',
    duration_ms: 274000,
    version_tag: 'original',
    is_original: true,
    qualities: [
      { quality: 'flac', verified: true },
      { quality: '320k', verified: true },
    ],
    source_name: '默认无损源',
  },
]

const playbackByDevice = new Map<string, DevicePlaybackState>()
const downloadsByDevice = new Map<string, MusicDownloadJob[]>()

export async function mockMusicSearch(
  _deviceId: string,
  keyword: string,
  platform: string,
  signal?: AbortSignal,
  page = 1,
): Promise<MusicRequestResponse> {
  await new Promise<void>((resolve, reject) => {
    const timer = window.setTimeout(resolve, 180)
    signal?.addEventListener('abort', () => {
      window.clearTimeout(timer)
      reject(new DOMException('Aborted', 'AbortError'))
    })
  })
  const q = keyword.trim().toLowerCase()
  const filtered = catalog.filter(item => {
    if (platform !== 'all' && item.platform !== platform) return false
    if (!q) return true
    const hay = `${item.title} ${item.artist} ${item.album} ${item.version_tag}`.toLowerCase()
    return q.split(/\s+/).every(token => hay.includes(token))
  })
  return {
    request_id: `req_search_${Date.now()}`,
    state: 'succeeded',
    result: {
      candidates: filtered.slice((page - 1) * 20, page * 20),
      total: filtered.length, page, limit: 20,
      partial_errors: [],
    },
  }
}

export async function mockMusicPlay(
  deviceId: string,
  trackId: string,
  quality: MusicQuality,
): Promise<MusicRequestResponse> {
  const track = catalog.find(item => item.track_id === trackId)
  const playback: DevicePlaybackState = {
    device_id: deviceId,
    session_id: `sess_${Date.now()}`,
    track_id: trackId,
    title: track?.title ?? trackId,
    artist: track?.artist ?? '未知歌手',
    status: 'playing',
    position_ms: 1200,
    duration_ms: track?.duration_ms ?? 232000,
    volume_pct: 75,
    requested_quality: quality,
    actual_quality: quality === 'hires' ? 'flac' : quality,
    format: quality === '320k' || quality === '128k' ? 'mp3' : 'flac',
    bitrate_kbps: quality === '320k' ? 320 : 940,
    quality_evidence: 'verified',
    failover_reason: quality === 'hires' ? '主源无 hires 完整流，已回退至无损 flac' : null,
    error_reason: null,
  }
  playbackByDevice.set(deviceId, playback)
  return { request_id: `req_play_${Date.now()}`, state: 'succeeded', result: { playback } }
}

export async function mockMusicControl(
  deviceId: string,
  action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek' | 'status' | 'marquee',
  extra?: { volume_pct?: number; position_ms?: number; marquee_mode?: string },
): Promise<MusicRequestResponse> {
  const current = playbackByDevice.get(deviceId)
  if (!current) {
    return { request_id: `req_ctrl_${Date.now()}`, state: 'succeeded' }
  }
  const next: DevicePlaybackState = { ...current }
  if (action === 'pause') next.status = 'paused'
  else if (action === 'resume') next.status = 'playing'
  else if (action === 'stop') next.status = 'ended'
  else if (action === 'volume' && extra?.volume_pct !== undefined) next.volume_pct = extra.volume_pct
  else if (action === 'seek' && extra?.position_ms !== undefined) next.position_ms = extra.position_ms
  else if (action === 'marquee' && extra?.marquee_mode) next.marquee_mode = extra.marquee_mode
  playbackByDevice.set(deviceId, next)
  return { request_id: `req_ctrl_${Date.now()}`, state: 'succeeded', result: { playback: next } }
}

export async function mockMusicDownload(
  deviceId: string,
  input: {
    track_id: string
    quality: MusicQuality
    save_dir: string
    filename?: string
    overwrite: boolean
    include_lyric: boolean
    strict_quality?: boolean
  },
): Promise<MusicRequestResponse> {
  const track = catalog.find(item => item.track_id === input.track_id)
  const job: MusicDownloadJob = {
    job_id: `job_${Date.now()}`,
    request_id: `req_dl_${Date.now()}`,
    device_id: deviceId,
    track_id: input.track_id,
    title: track?.title ?? input.track_id,
    artist: track?.artist ?? '未知歌手',
    save_dir: input.save_dir || 'Music',
    filename: `${track?.artist ?? 'Artist'} - ${track?.title ?? 'Track'}.${input.quality === 'flac' ? 'flac' : 'mp3'}`,
    overwrite: input.overwrite,
    requested_quality: input.quality,
    actual_quality: input.quality,
    format: input.quality === 'flac' ? 'flac' : 'mp3',
    include_lyric: input.include_lyric,
    state: 'succeeded',
    received_bytes: 28_432_110,
    total_bytes: 28_432_110,
    saved_path: `${input.save_dir || 'Music'}/${track?.artist ?? 'Artist'} - ${track?.title ?? 'Track'}.${input.quality === 'flac' ? 'flac' : 'mp3'}`,
    verified_sha256: 'a84c91f2e04b77c9',
    lyric_warning: input.include_lyric ? null : null,
    error_reason: null,
    updated_at: Date.now(),
  }
  const existing = downloadsByDevice.get(deviceId) ?? []
  downloadsByDevice.set(deviceId, [job, ...existing])
  return { request_id: job.request_id, state: 'succeeded', result: { download: job } }
}

export function mockMusicDownloads(deviceId: string): MusicDownloadJob[] {
  return [...(downloadsByDevice.get(deviceId) ?? [])]
}
