import { useEffect, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { Search } from 'lucide-react'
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
import { settingsPath, useRouter } from '../app/router'
import { MfAlert, MfButton, MfInput, MfModal, MfSegmented, MfSelect, MfSpinner } from '../ui/Primitives'

const PLATFORMS = [
  { value: 'all', label: '全部' },
  { value: 'wy', label: '网易云' },
  { value: 'tx', label: 'QQ' },
  { value: 'kg', label: '酷狗' },
  { value: 'kw', label: '酷我' },
  { value: 'mg', label: '咪咕' },
]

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
  const [dlFilename, setDlFilename] = useState('')
  const [dlQuality, setDlQuality] = useState<MusicQuality>('flac')
  const [strictQuality, setStrictQuality] = useState(false)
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
      musicService.playTrack(
        device.id,
        candidate.track_id,
        quality,
        session.csrf_token,
        strictQuality ? { strict_quality: true } : undefined,
      ),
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
    mutationFn: ({ action, extra }: { action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek' | 'marquee'; extra?: { volume_pct?: number; position_ms?: number; marquee_mode?: string } }) =>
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
        filename: dlFilename.trim() || undefined,
        overwrite,
        include_lyric: includeLyric,
        strict_quality: strictQuality,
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
      <div className="max-w-[960px] mx-auto px-3 sm:px-4 py-6">
        <div className="mf-card">
          <div className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>当前设备不支持音乐功能</div>
        </div>
      </div>
    )
  }

  return (
    <div className="max-w-[960px] mx-auto px-3 sm:px-4 py-4 sm:py-6 flex flex-col gap-4">
      <div className="mf-card flex flex-col gap-3">
        <SourceHealth deviceId={device.id} onOpenAudioSettings={() => navigate(settingsPath('audio'))} />

        <div className="flex flex-wrap items-center gap-2.5">
          <div className="flex-1 min-w-[220px]">
            <MfInput
              placeholder="搜索歌曲或歌手…"
              leftIcon={<Search size={15} />}
              rightSection={deviceMusic?.searching ? <MfSpinner size={14} /> : undefined}
              maxLength={200}
              value={keyword}
              onCompositionStart={() => setComposing(true)}
              onCompositionEnd={e => {
                setComposing(false)
                setQuery(device.id, e.currentTarget.value)
              }}
              onChange={e => setQuery(device.id, e.currentTarget.value)}
            />
          </div>
          <div className="overflow-x-auto max-w-full">
            <MfSegmented
              value={platform}
              onChange={next => setQuery(device.id, keyword, next)}
              options={PLATFORMS}
            />
          </div>
          <label
            className="inline-flex items-center gap-1.5 text-xs cursor-pointer select-none"
            style={{ color: 'var(--mf-ink)' }}
          >
            <input
              type="checkbox"
              style={{ accentColor: 'var(--mf-accent)' }}
              checked={strictQuality}
              onChange={e => setStrictQuality(e.currentTarget.checked)}
            />
            <span>仅无损</span>
          </label>
        </div>

        {deviceMusic?.searchError && <MfAlert tone="danger">{deviceMusic.searchError}</MfAlert>}
        {actionError && <MfAlert tone="danger">{actionError}</MfAlert>}

        {playMutation.isPending && (
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <MfSpinner size={14} />
              <span className="text-xs" style={{ color: 'var(--mf-ink)' }}>
                准备播放 {playMutation.variables?.candidate.title}
              </span>
            </div>
            <MfButton
              size="xs"
              disabled={controlMutation.isPending || device.conn_state !== 'online'}
              onClick={() => controlMutation.mutate({ action: 'stop' })}
            >
              停止
            </MfButton>
          </div>
        )}

        <PlayerBar
          deviceName={device.name}
          playback={playback}
          busy={playbackBusy || device.conn_state !== 'online'}
          onControl={(action, extra) => controlMutation.mutate({ action, extra })}
        />
      </div>

      <div className="mf-card flex flex-col gap-3">
        <div className="flex items-center justify-between gap-2">
          <h2 className="text-[15px] font-semibold m-0" style={{ color: 'var(--mf-ink)' }}>曲目</h2>
          {(page > 1 || total > 20 || candidates.length === 20) && (
            <div className="flex items-center gap-2">
              <MfButton
                size="xs"
                disabled={page === 1 || deviceMusic?.searching || device.conn_state !== 'online'}
                onClick={() => setPage(device.id, page - 1)}
              >
                上一页
              </MfButton>
              <span className="text-xs tabular-nums" style={{ color: 'var(--mf-muted)' }}>第 {page} 页</span>
              <MfButton
                size="xs"
                disabled={page >= 20 || !candidates.length || (total <= page * 20 && candidates.length < 20) ||
                  deviceMusic?.searching || device.conn_state !== 'online'}
                onClick={() => setPage(device.id, page + 1)}
              >
                下一页
              </MfButton>
            </div>
          )}
        </div>

        {deviceMusic?.partialErrors.map(({ platform: source, error }) => (
          <div className="text-xs" style={{ color: 'var(--mf-muted)' }} key={source + error}>
            {PLATFORMS.find(p => p.value === source)?.label ?? source}：{error}
          </div>
        ))}

        <TrackList
          groups={groups}
          playingTrackId={playback?.status === 'playing' ? playback.track_id : null}
          busy={controlMutation.isPending || device.conn_state !== 'online'}
          onPlay={(candidate, quality) => playMutation.mutate({ candidate, quality })}
          onOpenDownload={candidate => {
            setOverwrite(false)
            setDlFilename('')
            setDownloadTarget(candidate)
          }}
        />
      </div>

      <div className="mf-card flex flex-col gap-3">
        <h2 className="text-[15px] font-semibold m-0" style={{ color: 'var(--mf-ink)' }}>下载队列</h2>
        <DownloadQueue
          deviceName={device.name}
          jobs={downloads}
          canManage={Boolean(device.music_download_manage)}
          busy={manageDlMutation.isPending || device.conn_state !== 'online'}
          onManage={(jobId, action) => manageDlMutation.mutate({ jobId, action })}
        />
      </div>

      <MfModal
        opened={Boolean(downloadTarget)}
        onClose={() => setDownloadTarget(null)}
        title={downloadTarget ? `下载：${downloadTarget.title}` : '下载'}
      >
        {downloadTarget && (
          <form onSubmit={e => { e.preventDefault(); downloadMutation.mutate(downloadTarget) }}>
            <div className="flex flex-col gap-3">
              <div className="text-xs" style={{ color: 'var(--mf-muted)' }}>
                {downloadTarget.artist} → {device.name}
              </div>
              <MfInput
                label="保存目录"
                placeholder="留空使用默认目录"
                value={saveDir}
                onChange={e => setSaveDir(e.currentTarget.value)}
                maxLength={512}
              />
              <MfInput
                label="自定义文件名"
                placeholder="留空默认 歌手 - 歌名"
                value={dlFilename}
                onChange={e => setDlFilename(e.currentTarget.value)}
                maxLength={120}
              />
              <MfSelect
                label="音质"
                value={dlQuality}
                onChange={e => e.currentTarget.value && setDlQuality(e.currentTarget.value as MusicQuality)}
                options={QUALITIES.map(q => ({ value: q, label: q.toUpperCase() }))}
              />
              <div className="flex flex-wrap items-center gap-4 pt-1">
                <label className="inline-flex items-center gap-1.5 text-[13px] cursor-pointer select-none" style={{ color: 'var(--mf-ink)' }}>
                  <input
                    type="checkbox"
                    style={{ accentColor: 'var(--mf-accent)' }}
                    checked={includeLyric}
                    onChange={e => setIncludeLyric(e.currentTarget.checked)}
                  />
                  <span>下载歌词</span>
                </label>
                <label className="inline-flex items-center gap-1.5 text-[13px] cursor-pointer select-none" style={{ color: 'var(--mf-ink)' }}>
                  <input
                    type="checkbox"
                    style={{ accentColor: 'var(--mf-accent)' }}
                    checked={overwrite}
                    onChange={e => setOverwrite(e.currentTarget.checked)}
                  />
                  <span>覆盖同名文件</span>
                </label>
                <label className="inline-flex items-center gap-1.5 text-[13px] cursor-pointer select-none" style={{ color: 'var(--mf-ink)' }}>
                  <input
                    type="checkbox"
                    style={{ accentColor: 'var(--mf-accent)' }}
                    checked={strictQuality}
                    onChange={e => setStrictQuality(e.currentTarget.checked)}
                  />
                  <span>严格无损</span>
                </label>
              </div>
              <div className="flex items-center justify-end gap-2 mt-2">
                <MfButton onClick={() => setDownloadTarget(null)}>取消</MfButton>
                <MfButton
                  variant="primary"
                  type="submit"
                  loading={downloadMutation.isPending}
                  disabled={device.conn_state !== 'online'}
                >
                  开始下载
                </MfButton>
              </div>
            </div>
          </form>
        )}
      </MfModal>
    </div>
  )
}
