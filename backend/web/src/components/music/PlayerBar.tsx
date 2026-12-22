import { useEffect, useRef, useState } from 'react'
import { Pause, Play, Square, Volume2 } from 'lucide-react'
import type { DevicePlaybackState } from '../../services/music'
import { formatDurationMs } from '../../services/music'

const PLAYBACK_LABELS: Record<DevicePlaybackState['status'], string> = {
  idle: '空闲',
  resolving: '解析中',
  buffering: '缓冲中',
  playing: '播放中',
  paused: '已暂停',
  ended: '已结束',
  failed: '播放失败',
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
  onControl: (action: 'pause' | 'resume' | 'stop' | 'volume' | 'seek', extra?: { volume_pct?: number; position_ms?: number }) => void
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
      <div className="music-player-bar is-idle">
        <span>设备「{deviceName}」当前无活跃播放。</span>
      </div>
    )
  }

  const evidenceText = playback.quality_evidence === 'verified'
    ? '实测'
    : playback.quality_evidence === 'estimated'
      ? '估算'
      : '未知'

  return (
    <section className="music-player-bar" aria-label={`${deviceName} 播放控制`}>
      <div className="player-info">
        <div className="player-title-row">
          <strong>{playback.title}</strong>
          <span className={'player-status-pill status-' + playback.status}>
            {PLAYBACK_LABELS[playback.status]}
          </span>
        </div>
        <p className="player-sub-row">
          {playback.artist}
          {' · '}{formatDurationMs(playback.position_ms)} / {formatDurationMs(playback.duration_ms)}
          {playback.format && ` · ${playback.format.toUpperCase()}`}
          {playback.actual_quality && ` · ${playback.actual_quality}（${evidenceText}${playback.bitrate_kbps ? ` ${playback.bitrate_kbps} kbps` : ''}）`}
        </p>
        {playback.duration_ms > 0 && (
          <input
            type="range"
            aria-label="播放进度"
            min={0}
            max={playback.duration_ms}
            step={1000}
            disabled={busy || playback.status === 'failed' || playback.status === 'ended'}
            value={draft?.action === 'seek' ? draft.value : playback.position_ms}
            onChange={e => adjust('seek', Number(e.target.value))}
          />
        )}
        {playback.failover_reason && (
          <p className="player-note" role="status">换源说明：{playback.failover_reason}</p>
        )}
        {playback.error_reason && (
          <p className="inline-error" role="alert">{playback.error_reason}</p>
        )}
      </div>

      <div className="player-controls">
        {playback.status === 'playing' ? (
          <button type="button" className="secondary-button" disabled={busy} onClick={() => onControl('pause')}>
            <Pause size={14} aria-hidden="true" /> 暂停
          </button>
        ) : (
          <button type="button" className="secondary-button" disabled={busy || playback.status !== 'paused'} onClick={() => onControl('resume')}>
            <Play size={14} aria-hidden="true" /> 继续
          </button>
        )}
        <button type="button" className="secondary-button" disabled={busy} onClick={() => onControl('stop')}>
          <Square size={13} aria-hidden="true" /> 停止
        </button>
        <label className="player-volume">
          <Volume2 size={14} aria-hidden="true" />
          <input
            type="range"
            min={0}
            max={100}
            disabled={busy}
            value={draft?.action === 'volume' ? draft.value : playback.volume_pct}
            aria-label="播放音量"
            onChange={e => adjust('volume', Number(e.target.value))}
          />
        </label>
      </div>
    </section>
  )
}
