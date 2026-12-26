import { ApiError, post, request } from '../api'
import { isDevMockEnabled } from '../mocks/probes'
import { mockMusicControl, mockMusicDownload, mockMusicDownloads, mockMusicPlay, mockMusicSearch } from '../mocks/music'

export type MusicVersionTag = 'original' | 'live' | 'dj' | 'remix' | 'cover' | 'accompaniment'
export type MusicQuality = '128k' | '192k' | '320k' | 'flac' | 'hires' | 'atmos' | 'atmos_plus' | 'master'
export type PlaybackStatus = 'idle' | 'resolving' | 'buffering' | 'playing' | 'paused' | 'ended' | 'failed'
export type DownloadState = 'queued' | 'resolving' | 'downloading' | 'verifying' | 'paused' | 'waiting_network' | 'succeeded' | 'failed' | 'cancelled' | 'unknown'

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
  pic?: string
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
  marquee_mode?: string | null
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
  session_id?: string | null
  result?: Partial<DevicePlaybackState> & {
    state?: string
    candidates?: MusicCandidate[]
    total?: number
    page?: number
    limit?: number
    partial_errors?: { platform: string; error: string }[]
    playback?: Partial<DevicePlaybackState> & { state?: string }
    download?: MusicDownloadJob
  }
  error_code?: string
  error_message?: string
}

// WinRT returns a nested playback snapshot. Helper/APK replies can carry
// the same fields directly, with state instead of status.
export function readPlayback(
  deviceId: string,
  response: MusicRequestResponse,
  previous: DevicePlaybackState | null,
): DevicePlaybackState | null {
  const result = response.result
  if (!result) return previous
  const data = { ...result, ...result.playback }
  const sessionId = data.session_id || response.session_id
  const prior = sessionId && sessionId !== previous?.session_id ? null : previous
  const raw = result.playback?.status ?? result.playback?.state ?? result.status ?? result.state
  if (raw === 'idle' || raw === 'stopped') return null
  const status = raw === 'error' ? 'failed' : raw ?? prior?.status
  if (status !== 'playing' && status !== 'paused' && status !== 'buffering' &&
      status !== 'resolving' && status !== 'ended' && status !== 'failed') return prior
  return {
    device_id: deviceId, status,
    session_id: sessionId ?? prior?.session_id ?? null,
    track_id: data.track_id ?? prior?.track_id ?? null,
    title: data.title ?? prior?.title ?? '设备播放',
    artist: data.artist ?? prior?.artist ?? '',
    position_ms: data.position_ms ?? prior?.position_ms ?? 0,
    duration_ms: data.duration_ms ?? prior?.duration_ms ?? 0,
    volume_pct: data.volume_pct ?? prior?.volume_pct ?? 100,
    requested_quality: data.requested_quality ?? prior?.requested_quality ?? null,
    actual_quality: data.actual_quality ?? prior?.actual_quality ?? null,
    format: data.format ?? prior?.format ?? null,
    bitrate_kbps: data.bitrate_kbps ?? prior?.bitrate_kbps ?? null,
    quality_evidence: data.quality_evidence ?? prior?.quality_evidence ?? 'unknown',
    failover_reason: data.failover_reason ?? prior?.failover_reason ?? null,
    error_reason: data.error_reason ?? null,
    marquee_mode: data.marquee_mode ?? prior?.marquee_mode ?? null,
  }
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

/** 判断音乐请求状态是否已进入终态。 */
function isTerminalMusicState(state: MusicRequestResponse['state']): boolean {
  return state === 'succeeded' || state === 'failed' || state === 'cancelled' || state === 'unknown'
}

/** 构造可被 AbortSignal 或 SSE 唤醒事件提前打断的短暂等待。 */
function waitForWakeupOrDelay(
  requestId: string,
  delayMs: number,
  signal?: AbortSignal,
): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new DOMException('Aborted', 'AbortError'))
      return
    }
    let settled = false
    const cleanup = () => {
      window.clearTimeout(timer)
      window.removeEventListener('ghosthand:music-request', onEvent)
      signal?.removeEventListener('abort', onAbort)
    }
    const finish = () => {
      if (settled) return
      settled = true
      cleanup()
      resolve()
    }
    const onAbort = () => {
      if (settled) return
      settled = true
      cleanup()
      reject(new DOMException('Aborted', 'AbortError'))
    }
    const onEvent = (ev: Event) => {
      const detail = (ev as CustomEvent<{ request_id?: string }>).detail
      if (detail?.request_id === requestId) finish()
    }
    const timer = window.setTimeout(finish, delayMs)
    window.addEventListener('ghosthand:music-request', onEvent)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

/** 查询单条设备音乐请求的最新状态与执行结果。 */
async function fetchMusicRequest(
  deviceId: string,
  requestId: string,
  signal?: AbortSignal,
): Promise<MusicRequestResponse> {
  return request<MusicRequestResponse>(
    `/api/devices/${encodeURIComponent(deviceId)}/music/requests/${encodeURIComponent(requestId)}`,
    { signal },
  )
}

/** 等待异步 202 音乐请求到达终态（结合 SSE 唤醒事件与退避轮询，避免把受理态当空结果）。 */
async function waitForMusicRequest(
  deviceId: string,
  initial: MusicRequestResponse,
  signal: AbortSignal | undefined,
  action: string,
): Promise<MusicRequestResponse> {
  let current = initial
  const transfer = action === 'music.download' || action === 'download.resume'
  const deadline = Date.now() + (transfer ? 185_000 : action === 'music.play' ? 125_000 : 35_000)
  let attempt = 0

  while (!isTerminalMusicState(current.state)) {
    // Once Core reports the job, the queue owns progress and cancellation.
    // Accepted/sent alone does not mean the job exists on the device.
    if (transfer && current.state === 'running' && current.result?.state &&
        ['queued', 'resolving', 'transferring', 'downloading', 'verifying', 'paused', 'waiting_network'].includes(current.result.state)) {
      return current
    }
    const remaining = deadline - Date.now()
    if (remaining <= 0) {
      throw new ApiError(504, '等待设备回执超时，结果尚未确认，请先查看设备状态。')
    }
    const waitMs = Math.min(remaining, attempt < 2 ? 250 : attempt < 6 ? 500 : 800)
    await waitForWakeupOrDelay(current.request_id, waitMs, signal)
    current = await fetchMusicRequest(deviceId, current.request_id, signal)
    attempt += 1
  }

  if (current.state === 'unknown') {
    throw new ApiError(504, '设备回执中断，结果待核实，请先查看设备状态。')
  }
  if (current.state !== 'succeeded') {
    const detail = current.error_message || current.error_code || '设备音乐请求执行失败。'
    throw new ApiError(502, detail)
  }
  return current
}

async function submitRequest(
  deviceId: string,
  action: string,
  params: Record<string, unknown>,
  csrf: string,
  signal?: AbortSignal,
  options?: { strict_quality?: boolean },
): Promise<MusicRequestResponse> {
  try {
    const body: Record<string, unknown> = {
      action,
      idempotency_key: makeIdempotencyKey(action),
      params,
    }
    if (options && options.strict_quality !== undefined) {
      body.options = { strict_quality: options.strict_quality }
    }
    const accepted = await request<MusicRequestResponse>(
      `/api/devices/${encodeURIComponent(deviceId)}/music/requests`,
      {
        ...post(body, csrf),
        signal,
      },
    )
    return await waitForMusicRequest(deviceId, accepted, signal, action)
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
    page = 1,
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicSearch(deviceId, keyword, platform, signal, page)
    }
    return submitRequest(deviceId, 'music.search', { keyword, platform, page, limit: 20 }, csrf, signal)
  },

  async playTrack(
    deviceId: string,
    trackId: string,
    quality: MusicQuality,
    csrf: string,
    options?: { strict_quality?: boolean },
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicPlay(deviceId, trackId, quality)
    }
    return submitRequest(deviceId, 'music.play', { track_id: trackId, quality }, csrf, undefined, options)
  },

  async status(deviceId: string, csrf: string, signal?: AbortSignal): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) return mockMusicControl(deviceId, 'status')
    try {
      return await request<MusicRequestResponse>(
        `/api/devices/${encodeURIComponent(deviceId)}/music/status`,
        { ...post({}, csrf), signal },
      )
    } catch (error) {
      // Controllers deployed before the live status route use the job API.
      if (!(error instanceof ApiError) || ![404, 405, 501].includes(error.status)) throw error
      return submitRequest(deviceId, 'music.control', { action: 'status' }, csrf, signal)
    }
  },

  async control(
    deviceId: string,
    action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek' | 'marquee',
    csrf: string,
    extra?: { volume_pct?: number; position_ms?: number; marquee_mode?: string },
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
      filename?: string
      overwrite: boolean
      include_lyric: boolean
      strict_quality?: boolean
    },
    csrf: string,
  ): Promise<MusicRequestResponse> {
    if (isDevMockEnabled()) {
      return mockMusicDownload(deviceId, input)
    }
    const { save_dir, filename, strict_quality, ...rest } = input
    const params: Record<string, unknown> = { ...rest }
    if (save_dir) params.save_dir = save_dir
    if (filename) params.filename = filename
    return submitRequest(
      deviceId,
      'music.download',
      params,
      csrf,
      undefined,
      strict_quality ? { strict_quality: true } : undefined,
    )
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
