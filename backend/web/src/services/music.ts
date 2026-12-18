import { ApiError, post, request } from '../api'
import { isDevMockEnabled } from '../mocks/probes'
import { mockMusicControl, mockMusicDownload, mockMusicDownloads, mockMusicPlay, mockMusicSearch } from '../mocks/music'

export type MusicVersionTag = 'original' | 'live' | 'dj' | 'remix' | 'cover' | 'accompaniment'
export type MusicQuality = '128k' | '192k' | '320k' | 'flac' | 'hires' | 'atmos' | 'atmos_plus' | 'master'
export type PlaybackStatus = 'idle' | 'resolving' | 'buffering' | 'playing' | 'paused' | 'ended' | 'failed'
export type DownloadState = 'queued' | 'resolving' | 'downloading' | 'verifying' | 'paused' | 'succeeded' | 'failed' | 'cancelled'

export type MusicCandidate = {
  track_id: string
  platform: 'wy' | 'tx' | 'kg' | 'kw' | 'mg'
  song_id: string
  title: string
  artist: string
  album: string
  duration_ms: number | null
  version_tag: MusicVersionTag
  is_original: boolean
  qualities: { quality: MusicQuality; verified: boolean }[]
  source_name?: string
}

export type RecordingGroup = {
  group_key: string
  title: string
  artist: string
  album: string
  duration_ms: number | null
  version_tag: MusicVersionTag
  is_original: boolean
  variants: MusicCandidate[]
}

export type DevicePlaybackState = {
  device_id: string
  session_id: string | null
  track_id: string | null
  title: string
  artist: string
  status: PlaybackStatus
  position_ms: number
  duration_ms: number
  volume_pct: number
  requested_quality: MusicQuality | null
  actual_quality: string | null
  format: string | null
  bitrate_kbps: number | null
  quality_evidence: 'verified' | 'estimated' | 'unknown'
  failover_reason: string | null
  error_reason: string | null
}

export type MusicDownloadJob = {
  job_id: string
  request_id: string
  device_id: string
  track_id: string
  title: string
  artist: string
  save_dir: string
  filename: string
  overwrite: boolean
  requested_quality: MusicQuality
  actual_quality: string | null
  format: string | null
  include_lyric: boolean
  state: DownloadState
  received_bytes: number
  total_bytes: number | null
  saved_path: string | null
  verified_sha256: string | null
  lyric_warning: string | null
  error_reason: string | null
  updated_at: number
}

export type MusicRequestResponse = {
  request_id: string
  state: 'accepted' | 'sent' | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'unknown'
  result?: {
    candidates?: MusicCandidate[]
    partial_errors?: { platform: string; error: string }[]
    playback?: DevicePlaybackState
    download?: MusicDownloadJob
  }
  error_code?: string
  error_message?: string
}

export class MusicApiUnavailableError extends Error {
  constructor() {
    super('当前服务端版本尚未提供 2.0 音乐请求接口，请使用对话页音频工具。')
  }
}

export const musicDownloadsKey = (deviceId: string) => ['music-downloads', deviceId] as const

export function groupCandidatesByRecording(candidates: MusicCandidate[]): RecordingGroup[] {
  const map = new Map<string, RecordingGroup>()
  for (const item of candidates) {
    const key = [
      item.title.trim().toLowerCase(),
      item.artist.trim().toLowerCase(),
      item.version_tag,
    ].join('::')
    const existing = map.get(key)
    if (existing) {
      if (!existing.variants.some(v => v.track_id === item.track_id)) {
        existing.variants.push(item)
      }
    } else {
      map.set(key, {
        group_key: key,
        title: item.title,
        artist: item.artist,
        album: item.album,
        duration_ms: item.duration_ms,
        version_tag: item.version_tag,
        is_original: item.is_original,
        variants: [item],
      })
    }
  }
  return [...map.values()]
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (!ms || ms <= 0) return '--:--'
  const totalSec = Math.floor(ms / 1000)
  const min = Math.floor(totalSec / 60)
  const sec = totalSec % 60
  return `${min}:${String(sec).padStart(2, '0')}`
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${bytes} B`
}

function makeIdempotencyKey(prefix: string): string {
  return `${prefix}_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`
}

async function submitRequest(
  deviceId: string,
  action: string,
  params: Record<string, unknown>,
  csrf: string,
  signal?: AbortSignal,
): Promise<MusicRequestResponse> {
  try {
    return await request<MusicRequestResponse>(
      `/api/devices/${encodeURIComponent(deviceId)}/music/requests`,
      {
        ...post({ action, idempotency_key: makeIdempotencyKey(action), params }, csrf),
        signal,
      },
    )
  } catch (err) {
    if (err instanceof ApiError && (err.status === 404 || err.status === 405 || err.status === 501)) {
      throw new MusicApiUnavailableError()
    }
    throw err
  }
}

export const musicService = {
  async search(
    deviceId: string,
    keyword: string,
    platform: string,
    csrf: string,
    signal?: AbortSignal,
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicSearch(deviceId, keyword, platform, signal)
    }
    return submitRequest(deviceId, 'music.search', { keyword, platform, page: 1, limit: 20 }, csrf, signal)
  },

  async playTrack(
    deviceId: string,
    trackId: string,
    quality: MusicQuality,
    csrf: string,
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicPlay(deviceId, trackId, quality)
    }
    return submitRequest(deviceId, 'music.play', { track_id: trackId, quality }, csrf)
  },

  async control(
    deviceId: string,
    action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek',
    csrf: string,
    extra?: { volume_pct?: number; position_ms?: number },
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicControl(deviceId, action, extra)
    }
    return submitRequest(deviceId, 'music.control', { action, ...extra }, csrf)
  },

  async startDownload(
    deviceId: string,
    input: {
      track_id: string
      quality: MusicQuality
      save_dir: string
      overwrite: boolean
      include_lyric: boolean
    },
    csrf: string,
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicDownload(deviceId, input)
    }
    return submitRequest(deviceId, 'music.download', input, csrf)
  },

  async manageDownload(
    deviceId: string,
    jobId: string,
    action: 'download.pause' | 'download.resume' | 'download.cancel',
    csrf: string,
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicControl(deviceId, action === 'download.cancel' ? 'stop' : 'pause')
    }
    return submitRequest(deviceId, action, { job_id: jobId }, csrf)
  },

  async listDownloads(deviceId: string, signal?: AbortSignal): Promise<MusicDownloadJob[]> {
    if (isDevMockEnabled()) {
      return mockMusicDownloads(deviceId)
    }
    try {
      return await request<MusicDownloadJob[]>(
        `/api/devices/${encodeURIComponent(deviceId)}/music/downloads`,
        { signal },
      )
    } catch (err) {
      if (err instanceof ApiError && (err.status === 404 || err.status === 405 || err.status === 501)) {
        return []
      }
      throw err
    }
  },
}
