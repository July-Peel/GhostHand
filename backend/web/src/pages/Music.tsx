import { useEffect, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { LoaderCircle, Music2, Search } from 'lucide-react'
import { errorText } from '../api'
import type { Device, Session } from '../api'
import {
  groupCandidatesByRecording,
  MusicApiUnavailableError,
  musicDownloadsKey,
  musicService,
} from '../services/music'
import type { MusicCandidate, MusicQuality } from '../services/music'
import { usePlayerStore } from '../state/player'
import { TrackList } from '../components/music/TrackList'
import { PlayerBar } from '../components/music/PlayerBar'
import { DownloadQueue } from '../components/music/DownloadQueue'
import { SourceHealth } from '../components/music/SourceHealth'
import { deviceChatPath, settingsPath, useRouter } from '../app/router'

const PLATFORMS = [
  { id: 'all', label: '全部平台' },
  { id: 'wy', label: '网易云' },
  { id: 'tx', label: 'QQ音乐' },
  { id: 'kg', label: '酷狗' },
  { id: 'kw', label: '酷我' },
  { id: 'mg', label: '咪咕' },
] as const

const QUALITIES: MusicQuality[] = ['flac', 'hires', '320k', '192k', '128k']

export function MusicPage({ device, session }: { device: Device; session: Session }) {
  const { navigate } = useRouter()
  const supported = !device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'android')

  const deviceMusic = usePlayerStore(s => s.byDevice[device.id])
  const setQuery = usePlayerStore(s => s.setQuery)
  const beginSearch = usePlayerStore(s => s.beginSearch)
  const completeSearch = usePlayerStore(s => s.completeSearch)
  const failSearch = usePlayerStore(s => s.failSearch)
  const setPlayback = usePlayerStore(s => s.setPlayback)
  const setDownloads = usePlayerStore(s => s.setDownloads)
  const upsertDownload = usePlayerStore(s => s.upsertDownload)

  const keyword = deviceMusic?.keyword ?? ''
  const platform = deviceMusic?.platform ?? 'all'
  const candidates = deviceMusic?.candidates ?? []
  const playback = deviceMusic?.playback ?? null
  const downloads = deviceMusic?.downloads ?? []

  const composingRef = useRef(false)
  const abortRef = useRef<AbortController | null>(null)
  const [downloadTarget, setDownloadTarget] = useState<MusicCandidate | null>(null)
  const [saveDir, setSaveDir] = useState('Music')
  const [dlQuality, setDlQuality] = useState<MusicQuality>('flac')
  const [overwrite, setOverwrite] = useState(false)
  const [includeLyric, setIncludeLyric] = useState(true)
  const [actionError, setActionError] = useState('')

  const downloadsQuery = useQuery({
    queryKey: musicDownloadsKey(device.id),
    queryFn: ({ signal }) => musicService.listDownloads(device.id, signal),
    enabled: supported,
    retry: false,
  })

  useEffect(() => {
    if (downloadsQuery.data) setDownloads(device.id, downloadsQuery.data)
  }, [device.id, downloadsQuery.data, setDownloads])

  // Debounced search (300ms) with IME composition guard & generation deduplication (Stage 2 B05 #2).
  useEffect(() => {
    if (!supported) return
    const trimmed = keyword.trim()
    if (!trimmed) {
      abortRef.current?.abort()
      return
    }
    if (composingRef.current) return

    const timer = window.setTimeout(() => {
      if (composingRef.current) return
      abortRef.current?.abort()
      const controller = new AbortController()
      abortRef.current = controller
      const gen = beginSearch(device.id)

      musicService.search(device.id, trimmed, platform, session.csrf_token, controller.signal)
        .then(res => {
          completeSearch(
            device.id,
            gen,
            res.result?.candidates ?? [],
            res.result?.partial_errors ?? [],
          )
        })
        .catch(err => {
          if (err instanceof DOMException && err.name === 'AbortError') return
          const msg = err instanceof MusicApiUnavailableError ? err.message : errorText(err)
          failSearch(device.id, gen, msg)
        })
    }, 300)

    return () => {
      window.clearTimeout(timer)
    }
  }, [device.id, keyword, platform, supported, session.csrf_token, beginSearch, completeSearch, failSearch])

  const groups = useMemo(() => groupCandidatesByRecording(candidates), [candidates])

  const playMutation = useMutation({
    mutationFn: ({ candidate, quality }: { candidate: MusicCandidate; quality: MusicQuality }) =>
      musicService.playTrack(device.id, candidate.track_id, quality, session.csrf_token),
    onSuccess: res => {
      setActionError('')
      if (res.result?.playback) setPlayback(device.id, res.result.playback)
    },
    onError: err => setActionError(err instanceof MusicApiUnavailableError ? err.message : errorText(err)),
  })

  const controlMutation = useMutation({
    mutationFn: ({ action, extra }: { action: 'pause' | 'resume' | 'stop' | 'volume'; extra?: { volume_pct?: number } }) =>
      musicService.control(device.id, action, session.csrf_token, extra),
    onSuccess: res => {
      setActionError('')
      if (res.result?.playback) setPlayback(device.id, res.result.playback)
    },
    onError: err => setActionError(errorText(err)),
  })

  const downloadMutation = useMutation({
    mutationFn: (candidate: MusicCandidate) =>
      musicService.startDownload(device.id, {
        track_id: candidate.track_id,
        quality: dlQuality,
        save_dir: saveDir.trim() || 'Music',
        overwrite,
        include_lyric: includeLyric,
      }, session.csrf_token),
    onSuccess: res => {
      setActionError('')
      setDownloadTarget(null)
      if (res.result?.download) upsertDownload(device.id, res.result.download)
      void downloadsQuery.refetch()
    },
    onError: err => setActionError(err instanceof MusicApiUnavailableError ? err.message : errorText(err)),
  })

  const manageDlMutation = useMutation({
    mutationFn: ({ jobId, action }: { jobId: string; action: 'download.pause' | 'download.resume' | 'download.cancel' }) =>
      musicService.manageDownload(device.id, jobId, action, session.csrf_token),
    onSuccess: () => void downloadsQuery.refetch(),
    onError: err => setActionError(errorText(err)),
  })

  if (!supported) {
    return (
      <div className="page-scroll">
        <div className="page-container">
          <header className="page-header-card">
            <div>
              <h1>设备音乐 · {device.name}</h1>
              <p className="settings-hint">首版音乐搜索、播放与下载仅面向声明支持的 Windows 与 Android 节点。</p>
            </div>
          </header>
        </div>
      </div>
    )
  }

  return (
    <div className="page-scroll">
      <div className="page-container">
        <header className="page-header-card">
          <div>
            <div className="agent-actions">
              <Music2 size={18} aria-hidden="true" />
              <h1>设备音乐 · {device.name}</h1>
            </div>
            <p className="settings-hint">
              当前播放与下载目标设备：<strong>{device.name}</strong>（{device.platform} · {device.conn_state === 'online' ? '在线' : '离线'}）。切换设备不会误发停止指令给其他设备。
            </p>
          </div>
          <div className="page-header-actions">
            <button type="button" className="secondary-button" onClick={() => navigate(deviceChatPath(device.id))}>
              返回对话
            </button>
          </div>
        </header>

        <div className="page-section-card">
          <SourceHealth deviceId={device.id} onOpenAudioSettings={() => navigate(settingsPath('audio'))} />

          <div className="music-search-bar">
            <div className="overview-search">
              <Search size={16} aria-hidden="true" />
              <input
                aria-label="搜索歌曲或歌手"
                placeholder="输入歌手与歌名，如：司南 春三月…"
                maxLength={200}
                value={keyword}
                onCompositionStart={() => { composingRef.current = true }}
                onCompositionEnd={e => {
                  composingRef.current = false
                  setQuery(device.id, e.currentTarget.value)
                }}
                onChange={e => setQuery(device.id, e.target.value)}
              />
              {deviceMusic?.searching && <LoaderCircle size={15} className="spin" aria-label="搜索中" />}
            </div>

            <select
              aria-label="筛选音乐平台"
              value={platform}
              onChange={e => setQuery(device.id, keyword, e.target.value)}
            >
              {PLATFORMS.map(p => <option key={p.id} value={p.id}>{p.label}</option>)}
            </select>
          </div>

          {deviceMusic?.searchError && <p className="inline-error" role="alert">{deviceMusic.searchError}</p>}
          {actionError && <p className="inline-error" role="alert">{actionError}</p>}

          <PlayerBar
            deviceName={device.name}
            playback={playback}
            busy={controlMutation.isPending}
            onControl={(action, extra) => controlMutation.mutate({ action, extra })}
          />

          {downloadTarget && (
            <form
              className="target-editor-panel"
              onSubmit={e => { e.preventDefault(); downloadMutation.mutate(downloadTarget) }}
            >
              <div className="target-editor-header">
                <h3>下载到「{device.name}」：{downloadTarget.title} — {downloadTarget.artist}</h3>
                <button type="button" className="text-button" onClick={() => setDownloadTarget(null)}>取消</button>
              </div>
              <div className="target-editor-grid">
                <label>
                  保存目录
                  <input value={saveDir} onChange={e => setSaveDir(e.target.value)} maxLength={512} />
                </label>
                <label>
                  期望音质
                  <select value={dlQuality} onChange={e => setDlQuality(e.target.value as MusicQuality)}>
                    {QUALITIES.map(q => <option key={q} value={q}>{q.toUpperCase()}</option>)}
                  </select>
                </label>
              </div>
              <div className="agent-actions">
                <label className="target-editor-checkbox">
                  <input type="checkbox" checked={includeLyric} onChange={e => setIncludeLyric(e.target.checked)} />
                  <span>同时下载歌词</span>
                </label>
                <label className="target-editor-checkbox">
                  <input type="checkbox" checked={overwrite} onChange={e => setOverwrite(e.target.checked)} />
                  <span>覆盖同名文件</span>
                </label>
              </div>
              <div className="agent-actions">
                <button type="submit" className="primary-button" disabled={downloadMutation.isPending}>
                  {downloadMutation.isPending ? '正在提交…' : '确认下载到设备'}
                </button>
              </div>
            </form>
          )}
        </div>

        <section className="page-section-card">
          <h2>候选曲目</h2>
          <TrackList
            groups={groups}
            playingTrackId={playback?.status === 'playing' ? playback.track_id : null}
            busy={playMutation.isPending}
            onPlay={(candidate, quality) => playMutation.mutate({ candidate, quality })}
            onOpenDownload={candidate => setDownloadTarget(candidate)}
          />
        </section>

        <section className="page-section-card">
          <h2>设备下载队列</h2>
          <DownloadQueue
            deviceName={device.name}
            jobs={downloads}
            canManage={Boolean(device.music_download_manage)}
            busy={manageDlMutation.isPending}
            onManage={(jobId, action) => manageDlMutation.mutate({ jobId, action })}
          />
        </section>
      </div>
    </div>
  )
}
