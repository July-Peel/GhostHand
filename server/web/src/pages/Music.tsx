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
  readPlayback,
} from '../services/music'
import type { MusicCandidate, MusicQuality } from '../services/music'
import { usePlayerStore } from '../state/player'
import { TrackList } from '../components/music/TrackList'
import { PlayerBar } from '../components/music/PlayerBar'
import { DownloadQueue } from '../components/music/DownloadQueue'
import { SourceHealth } from '../components/music/SourceHealth'
import { PinChips } from '../components/pin-ui/Chips'
import { deviceChatPath, settingsPath, useRouter } from '../app/router'

const PLATFORMS = [
  { id: 'all', label: '全部平台' },
  { id: 'wy', label: '网易云' },
  { id: 'tx', label: 'QQ音乐' },
  { id: 'kg', label: '酷狗' },
  { id: 'kw', label: '酷我' },
  { id: 'mg', label: '咪咕' },
] as const

const QUALITIES: MusicQuality[] = ['flac', 'hires', '320k', '192k', '128k', 'atmos', 'atmos_plus', 'master']

export function MusicPage({ device, session }: { device: Device; session: Session }) {
  const { navigate } = useRouter()
  const supported = !device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'android')

  const deviceMusic = usePlayerStore(s => s.byDevice[device.id])
  const setQuery = usePlayerStore(s => s.setQuery)
  const setPage = usePlayerStore(s => s.setPage)
  const beginSearch = usePlayerStore(s => s.beginSearch)
  const completeSearch = usePlayerStore(s => s.completeSearch)
  const failSearch = usePlayerStore(s => s.failSearch)
  const setPlayback = usePlayerStore(s => s.setPlayback)
  const setDownloads = usePlayerStore(s => s.setDownloads)
  const upsertDownload = usePlayerStore(s => s.upsertDownload)

  const keyword = deviceMusic?.keyword ?? ''
  const platform = deviceMusic?.platform ?? 'all'
  const page = deviceMusic?.page ?? 1
  const total = deviceMusic?.total ?? 0
  const candidates = deviceMusic?.candidates ?? []
  const playback = deviceMusic?.playback ?? null
  const downloads = deviceMusic?.downloads ?? []

  const [composing, setComposing] = useState(false)
  const playbackRevision = useRef(0)
  const abortRef = useRef<AbortController | null>(null)
  const [downloadTarget, setDownloadTarget] = useState<MusicCandidate | null>(null)
  const [saveDir, setSaveDir] = useState('')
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
    if (!supported || device.conn_state !== 'online') return
    const trimmed = keyword.trim()
    if (!trimmed) {
      abortRef.current?.abort()
      return
    }
    if (composing) return

    const timer = window.setTimeout(() => {
      abortRef.current?.abort()
      const controller = new AbortController()
      abortRef.current = controller
      const gen = beginSearch(device.id)

      musicService.search(device.id, trimmed, platform, session.csrf_token, controller.signal, page)
        .then(res => {
          if (controller.signal.aborted) return
          completeSearch(
            device.id,
            gen,
            res.result?.candidates ?? [],
            res.result?.partial_errors ?? [],
            res.result?.total,
          )
        })
        .catch(err => {
          if (controller.signal.aborted || (err instanceof DOMException && err.name === 'AbortError')) return
          const msg = err instanceof MusicApiUnavailableError ? err.message : errorText(err)
          failSearch(device.id, gen, msg)
        })
    }, 300)

    return () => {
      window.clearTimeout(timer)
      abortRef.current?.abort()
    }
  }, [device.id, device.conn_state, composing, keyword, page, platform, supported, session.csrf_token, beginSearch, completeSearch, failSearch])

  const groups = useMemo(() => groupCandidatesByRecording(candidates), [candidates])

  useEffect(() => () => { playbackRevision.current++ }, [])

  const playMutation = useMutation({
    mutationFn: ({ candidate, quality }: { candidate: MusicCandidate; quality: MusicQuality }) =>
      musicService.playTrack(device.id, candidate.track_id, quality, session.csrf_token),
    onMutate: () => ++playbackRevision.current,
    onSuccess: (res, _, revision) => {
      if (revision !== playbackRevision.current) return
      setActionError('')
      setPlayback(device.id, readPlayback(device.id, res, null))
    },
    onError: (err, _, revision) => {
      if (revision === playbackRevision.current) setActionError(err instanceof MusicApiUnavailableError ? err.message : errorText(err))
    },
  })

  const controlMutation = useMutation({
    mutationFn: ({ action, extra }: { action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek'; extra?: { volume_pct?: number; position_ms?: number } }) =>
      musicService.control(device.id, action, session.csrf_token, extra),
    onMutate: () => ++playbackRevision.current,
    onSuccess: (res, { action }, revision) => {
      if (revision !== playbackRevision.current) return
      setActionError('')
      const current = usePlayerStore.getState().getDeviceState(device.id).playback
      setPlayback(device.id, action === 'stop' ? null : readPlayback(device.id, res, current))
    },
    onError: (err, _, revision) => {
      if (revision === playbackRevision.current) setActionError(errorText(err))
    },
  })

  const playbackBusy = playMutation.isPending || controlMutation.isPending
  useEffect(() => {
    if (!supported || device.conn_state !== 'online' || playbackBusy) return
    const revision = playbackRevision.current
    let timer: number | undefined
    let pending: AbortController | undefined
    let disposed = false
    const currentPlayback = () => usePlayerStore.getState().getDeviceState(device.id).playback

    // Only display device measurements. Schedule the next request after this one settles.
    async function refresh() {
      if (disposed || document.hidden || pending || revision !== playbackRevision.current) return
      const controller = new AbortController()
      pending = controller
      let failed = false
      try {
        const result = await musicService.status(device.id, session.csrf_token, controller.signal)
        if (!controller.signal.aborted && revision === playbackRevision.current) {
          setPlayback(device.id, readPlayback(device.id, result, currentPlayback()))
        }
      } catch {
        failed = true
      } finally {
        if (pending === controller) pending = undefined
      }
      if (controller.signal.aborted || disposed || document.hidden || revision !== playbackRevision.current) return
      const status = currentPlayback()?.status
      if (status === 'playing' || status === 'buffering' || status === 'resolving') {
        timer = window.setTimeout(refresh, failed ? 15_000 : status === 'playing' ? 5000 : 2000)
      }
    }
    function onVisibilityChange() {
      window.clearTimeout(timer)
      if (document.hidden) {
        pending?.abort()
        pending = undefined
      } else {
        void refresh()
      }
    }
    timer = window.setTimeout(refresh, 0)
    document.addEventListener('visibilitychange', onVisibilityChange)
    window.addEventListener('ghosthand:audio-refresh', onVisibilityChange)
    return () => {
      disposed = true
      window.clearTimeout(timer)
      pending?.abort()
      document.removeEventListener('visibilitychange', onVisibilityChange)
      window.removeEventListener('ghosthand:audio-refresh', onVisibilityChange)
    }
  }, [device.id, device.conn_state, supported, session.csrf_token, playbackBusy, setPlayback])

  const downloadMutation = useMutation({
    mutationFn: (candidate: MusicCandidate) =>
      musicService.startDownload(device.id, {
        track_id: candidate.track_id,
        quality: dlQuality,
        save_dir: saveDir.trim(),
        overwrite,
        include_lyric: includeLyric,
      }, session.csrf_token),
    onSuccess: (res, candidate) => {
      setActionError('')
      setDownloadTarget(current => current === candidate ? null : current)
      if (res.result?.download) upsertDownload(device.id, res.result.download)
    },
    onSettled: () => void downloadsQuery.refetch(),
    onError: err => setActionError(err instanceof MusicApiUnavailableError ? err.message : errorText(err)),
  })

  const manageDlMutation = useMutation({
    mutationFn: ({ jobId, action }: { jobId: string; action: 'download.pause' | 'download.resume' | 'download.cancel' }) =>
      musicService.manageDownload(device.id, jobId, action, session.csrf_token),
    onSuccess: () => setActionError(''),
    onSettled: () => void downloadsQuery.refetch(),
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
                onCompositionStart={() => setComposing(true)}
                onCompositionEnd={e => {
                  setComposing(false)
                  setQuery(device.id, e.currentTarget.value)
                }}
                onChange={e => setQuery(device.id, e.target.value)}
              />
              {deviceMusic?.searching && <LoaderCircle size={15} className="spin" aria-label="搜索中" />}
            </div>

            <PinChips
              compact
              ariaLabel="筛选音乐平台"
              value={platform}
              onSelect={next => setQuery(device.id, keyword, next)}
              items={PLATFORMS.map(p => ({ id: p.id, label: p.label }))}
            />
          </div>

          {deviceMusic?.searchError && <p className="inline-error" role="alert">{deviceMusic.searchError}</p>}
          {actionError && <p className="inline-error" role="alert">{actionError}</p>}

          {playMutation.isPending && (
            <div className="agent-actions" role="status">
              <span>正在准备播放 {playMutation.variables?.candidate.title}</span>
              <button type="button" className="secondary-button"
                disabled={controlMutation.isPending || device.conn_state !== 'online'}
                onClick={() => controlMutation.mutate({ action: 'stop' })}>
                停止播放
              </button>
            </div>
          )}

          <PlayerBar
            deviceName={device.name}
            playback={playback}
            busy={playbackBusy || device.conn_state !== 'online'}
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
                  <input placeholder="留空使用设备默认目录" value={saveDir} onChange={e => setSaveDir(e.target.value)} maxLength={512} />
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
                <button type="submit" className="primary-button" disabled={downloadMutation.isPending || device.conn_state !== 'online'}>
                  {downloadMutation.isPending ? '正在提交…' : '确认下载到设备'}
                </button>
              </div>
            </form>
          )}
        </div>

        <section className="page-section-card">
          <div className="target-editor-header">
            <h2>候选曲目</h2>
            {(page > 1 || total > 20 || candidates.length === 20) && (
              <nav className="agent-actions" aria-label="曲目分页">
                <button type="button" className="text-button"
                  disabled={page === 1 || deviceMusic?.searching || device.conn_state !== 'online'}
                  onClick={() => setPage(device.id, page - 1)}>上一页</button>
                <span aria-live="polite">第 {page} 页</span>
                <button type="button" className="text-button"
                  disabled={page >= 20 || !candidates.length || (total <= page * 20 && candidates.length < 20) ||
                    deviceMusic?.searching || device.conn_state !== 'online'}
                  onClick={() => setPage(device.id, page + 1)}>下一页</button>
              </nav>
            )}
          </div>
          {deviceMusic?.partialErrors.map(({ platform: source, error }) => (
            <p className="settings-hint" key={source + error}>{PLATFORMS.find(p => p.id === source)?.label ?? source} · {error}</p>
          ))}
          <TrackList
            groups={groups}
            playingTrackId={playback?.status === 'playing' ? playback.track_id : null}
            busy={controlMutation.isPending || device.conn_state !== 'online'}
            onPlay={(candidate, quality) => playMutation.mutate({ candidate, quality })}
            onOpenDownload={candidate => {
              setOverwrite(false)
              setDownloadTarget(candidate)
            }}
          />
        </section>

        <section className="page-section-card">
          <h2>设备下载队列</h2>
          <DownloadQueue
            deviceName={device.name}
            jobs={downloads}
            canManage={Boolean(device.music_download_manage)}
            busy={manageDlMutation.isPending || device.conn_state !== 'online'}
            onManage={(jobId, action) => manageDlMutation.mutate({ jobId, action })}
          />
        </section>
      </div>
    </div>
  )
}
