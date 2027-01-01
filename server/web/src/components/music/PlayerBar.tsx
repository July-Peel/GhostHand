import { useEffect, useRef, useState } from 'react'
import { Pause, Play, Square, Volume2 } from 'lucide-react'
import type { DevicePlaybackState } from '../../services/music'
import { formatDurationMs } from '../../services/music'
import { MfAlert, MfBadge, MfSelect } from '../../ui/Primitives'

const MARQUEE_OPTIONS = [
  { value: 'flash_then_banner', label: '跑马灯：提示+横幅' },
  { value: 'full', label: '跑马灯：全屏滚动' },
  { value: 'banner_only', label: '跑马灯：仅横幅' },
  { value: 'silent', label: '跑马灯：关闭' },
]

const PLAYBACK_LABELS: Record<DevicePlaybackState['status'], string> = {
  idle: '空闲',
  resolving: '解析中',
  buffering: '缓冲中',
  playing: '播放中',
  paused: '已暂停',
  ended: '已结束',
  failed: '失败',
}

const PLAYBACK_TONES: Record<DevicePlaybackState['status'], 'ok' | 'warn' | 'danger' | 'info' | 'muted'> = {
  idle: 'muted',
  resolving: 'info',
  buffering: 'info',
  playing: 'ok',
  paused: 'warn',
  ended: 'muted',
  failed: 'danger',
}

export function PlayerBar({
  deviceName,
  playback,
  busy,
  onControl,
}: {
  deviceName: string
  playback: DevicePlaybackState | null
  busy: boolean
  onControl: (action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek' | 'marquee', extra?: { volume_pct?: number; position_ms?: number; marquee_mode?: string }) => void
}) {
  const [draft, setDraft] = useState<{ action: 'volume' | 'seek'; value: number } | null>(null)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => {
    setDraft(null)
    return () => window.clearTimeout(timer.current)
  }, [busy, playback?.session_id, playback?.track_id])

  function adjust(action: 'volume' | 'seek', value: number) {
    window.clearTimeout(timer.current)
    setDraft({ action, value })
    timer.current = window.setTimeout(() => {
      onControl(action, action === 'seek' ? { position_ms: value } : { volume_pct: value })
    }, 250)
  }

  if (!playback || playback.status === 'idle') {
    return (
      <div className="mf-card-subtle !py-2.5 !px-3.5 text-xs" style={{ color: 'var(--mf-muted)' }}>
        {deviceName} · 当前无播放
      </div>
    )
  }

  const evidenceText = playback.quality_evidence === 'verified' ? '实测' : playback.quality_evidence === 'estimated' ? '估算' : ''
  const seekVal = draft?.action === 'seek' ? draft.value : playback.position_ms
  const volVal = draft?.action === 'volume' ? draft.value : playback.volume_pct

  return (
    <div className="mf-card-subtle !p-3.5 flex flex-col gap-2.5" aria-label={`${deviceName} 播放控制`}>
      <div className="flex items-center justify-between flex-wrap gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 flex-nowrap">
            <span className="text-[13.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
              {playback.title}
            </span>
            <MfBadge size="sm" tone={PLAYBACK_TONES[playback.status]}>
              {PLAYBACK_LABELS[playback.status]}
            </MfBadge>
          </div>
          <div className="text-xs truncate tabular-nums mt-0.5" style={{ color: 'var(--mf-muted)' }}>
            {playback.artist} · {formatDurationMs(seekVal)} / {formatDurationMs(playback.duration_ms)}
            {playback.format && ` · ${playback.format.toUpperCase()}`}
            {playback.actual_quality && ` · ${playback.actual_quality}${evidenceText ? ` (${evidenceText}${playback.bitrate_kbps ? ` ${playback.bitrate_kbps}k` : ''})` : ''}`}
          </div>
        </div>

        <div className="flex items-center gap-2 flex-wrap sm:flex-nowrap">
          {playback.status === 'playing' ? (
            <button
              type="button"
              className="mf-icon-btn active"
              disabled={busy}
              aria-label="暂停"
              title="暂停"
              onClick={() => onControl('pause')}
            >
              <Pause size={15} />
            </button>
          ) : (
            <button
              type="button"
              className="mf-icon-btn active"
              disabled={busy || playback.status !== 'paused'}
              aria-label="继续"
              title="继续"
              onClick={() => onControl('resume')}
            >
              <Play size={15} />
            </button>
          )}
          <button
            type="button"
            className="mf-icon-btn"
            disabled={busy}
            aria-label="停止"
            title="停止"
            onClick={() => onControl('stop')}
          >
            <Square size={14} />
          </button>
          <div className="flex items-center gap-1.5 w-[120px] flex-nowrap">
            <Volume2 size={15} style={{ color: 'var(--mf-muted)', flexShrink: 0 }} />
            <input
              type="range"
              className="w-full h-1.5 cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
              style={{ accentColor: 'var(--mf-accent)' }}
              min={0}
              max={100}
              disabled={busy}
              aria-label="播放音量"
              value={volVal}
              onChange={e => adjust('volume', Number(e.currentTarget.value))}
            />
          </div>
          <div className="w-[152px]">
            <MfSelect
              className="!min-h-[30px] !py-1 text-xs"
              aria-label="跑马灯模式"
              disabled={busy}
              value={playback.marquee_mode || 'flash_then_banner'}
              options={MARQUEE_OPTIONS}
              onChange={e => e.currentTarget.value && onControl('marquee', { marquee_mode: e.currentTarget.value })}
            />
          </div>
        </div>
      </div>

      {playback.duration_ms > 0 && (
        <input
          type="range"
          className="w-full h-1.5 cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          style={{ accentColor: 'var(--mf-accent)' }}
          min={0}
          max={playback.duration_ms}
          step={1000}
          title={formatDurationMs(seekVal)}
          aria-label="播放进度"
          disabled={busy || playback.status === 'failed' || playback.status === 'ended'}
          value={seekVal}
          onChange={e => adjust('seek', Number(e.currentTarget.value))}
        />
      )}

      {playback.failover_reason && (
        <div className="text-xs" style={{ color: 'var(--mf-muted)' }}>
          {playback.failover_reason}
        </div>
      )}
      {playback.error_reason && (
        <MfAlert tone="danger" className="py-1.5 text-xs">
          {playback.error_reason}
        </MfAlert>
      )}
    </div>
  )
}
