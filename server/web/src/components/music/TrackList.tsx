import { useState } from 'react'
import { ChevronDown, ChevronRight, Download, Play } from 'lucide-react'
import type { MusicCandidate, MusicQuality, RecordingGroup } from '../../services/music'
import { formatDurationMs } from '../../services/music'

const VERSION_LABELS: Record<string, string> = {
  original: '原版',
  live: 'Live',
  dj: 'DJ',
  remix: 'Remix',
  cover: '翻唱',
  accompaniment: '伴奏',
}

const PLATFORM_NAMES: Record<string, string> = {
  wy: '网易云',
  tx: 'QQ音乐',
  kg: '酷狗',
  kw: '酷我',
  mg: '咪咕',
}

function preferredQuality(candidate: MusicCandidate): MusicQuality {
  const available = new Set(candidate.qualities.map(item => item.quality))
  const order: MusicQuality[] = ['flac', 'hires', 'atmos', 'atmos_plus', 'master', '320k', '192k', '128k']
  return order.find(q => available.has(q)) ?? 'flac'
}

export function TrackList({
  groups,
  playingTrackId,
  busy,
  onPlay,
  onOpenDownload,
}: {
  groups: RecordingGroup[]
  playingTrackId: string | null
  busy: boolean
  onPlay: (candidate: MusicCandidate, quality: MusicQuality) => void
  onOpenDownload: (candidate: MusicCandidate) => void
}) {
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})

  if (groups.length === 0) {
    return <p className="probe-empty-note">输入歌手或歌名开始搜索；结果将按同一录音分组展示。</p>
  }

  return (
    <div className="music-track-list" role="list" aria-label="搜索结果">
      {groups.map(group => {
        const primary = group.variants[0]
        const isExpanded = Boolean(expanded[group.group_key])
        const hasMultiple = group.variants.length > 1
        const bestQuality: MusicQuality = preferredQuality(primary)

        return (
          <div key={group.group_key} className="music-group-card" role="listitem">
            <div className="music-group-row">
              <button
                type="button"
                className="icon-button"
                aria-expanded={isExpanded}
                aria-label={isExpanded ? '收起平台候选' : '展开平台候选'}
                disabled={!hasMultiple}
                onClick={() => setExpanded(prev => ({ ...prev, [group.group_key]: !prev[group.group_key] }))}
              >
                {hasMultiple ? (isExpanded ? <ChevronDown size={15} /> : <ChevronRight size={15} />) : <span style={{ width: 15 }} />}
              </button>

              <div className="music-track-main">
                <div className="music-track-title-line">
                  <strong>{group.title}</strong>
                  <span className={'version-tag tag-' + group.version_tag}>
                    {VERSION_LABELS[group.version_tag] ?? group.version_tag}
                  </span>
                  {hasMultiple && <span className="target-tag">{group.variants.length} 平台</span>}
                </div>
                <p className="music-track-meta">
                  {group.artist} · {group.album || '未知专辑'} · {formatDurationMs(group.duration_ms)}
                </p>
                <div className="music-quality-tags">
                  {primary.qualities.map(q => (
                    <span key={q.quality} className={'quality-pill' + (q.verified ? ' is-verified' : '')}>
                      {q.quality.toUpperCase()}{q.verified ? '' : ' · 可请求'}
                    </span>
                  ))}
                </div>
              </div>

              <div className="music-track-actions">
                <button
                  type="button"
                  className={playingTrackId === primary.track_id ? 'primary-button' : 'secondary-button'}
                  disabled={busy}
                  onClick={() => onPlay(primary, bestQuality)}
                >
                  <Play size={14} aria-hidden="true" />
                  <span>{playingTrackId === primary.track_id ? '播放中' : '播放'}</span>
                </button>
                <button
                  type="button"
                  className="secondary-button"
                  disabled={busy}
                  onClick={() => onOpenDownload(primary)}
                >
                  <Download size={14} aria-hidden="true" />
                  <span>下载</span>
                </button>
              </div>
            </div>

            {isExpanded && hasMultiple && (
              <div className="music-variants-drawer">
                {group.variants.map(variant => {
                  const vq: MusicQuality = preferredQuality(variant)
                  return (
                    <div key={variant.track_id} className="music-variant-row">
                      <span className="music-platform-pill">{PLATFORM_NAMES[variant.platform] ?? variant.platform}</span>
                      <code>{variant.track_id}</code>
                      <span className="music-variant-quals">
                        {variant.qualities.map(q => `${q.quality}${q.verified ? '' : '(可请求)'}`).join(' / ')}
                      </span>
                      <div className="agent-actions">
                        <button type="button" className="text-button" disabled={busy} onClick={() => onPlay(variant, vq)}>播放此源</button>
                        <button type="button" className="text-button" disabled={busy} onClick={() => onOpenDownload(variant)}>下载</button>
                      </div>
                    </div>
                  )
                })}
              </div>
            )}
          </div>
        )
      })}
    </div>
  )
}
