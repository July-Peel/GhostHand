import { useState } from 'react'
import { ChevronDown, ChevronRight, Download, Play } from 'lucide-react'
import type { MusicCandidate, MusicQuality, RecordingGroup } from '../../services/music'
import { formatDurationMs } from '../../services/music'
import { MfBadge, MfButton } from '../../ui/Primitives'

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
    return (
      <div className="text-[13px] text-center py-6" style={{ color: 'var(--mf-muted)' }}>
        输入歌手或歌名搜索
      </div>
    )
  }

  return (
    <div className="flex flex-col gap-2" role="list" aria-label="搜索结果">
      {groups.map(group => {
        const primary = group.variants[0]
        const isExpanded = Boolean(expanded[group.group_key])
        const hasMultiple = group.variants.length > 1
        const bestQuality: MusicQuality = preferredQuality(primary)
        const isPlaying = playingTrackId === primary.track_id

        return (
          <div key={group.group_key} className="mf-card-subtle !p-3" role="listitem">
            <div className="flex items-center justify-between flex-nowrap gap-3">
              <div className="flex items-center flex-nowrap gap-2 min-w-0 flex-1">
                <button
                  type="button"
                  className="mf-icon-btn sm ghost"
                  disabled={!hasMultiple}
                  aria-expanded={isExpanded}
                  aria-label="展开多平台"
                  onClick={() => setExpanded(prev => ({ ...prev, [group.group_key]: !prev[group.group_key] }))}
                >
                  {hasMultiple ? (isExpanded ? <ChevronDown size={15} /> : <ChevronRight size={15} />) : null}
                </button>

                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5 flex-wrap">
                    <span className="text-[13.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
                      {group.title}
                    </span>
                    <MfBadge size="sm" tone={group.version_tag === 'original' ? 'ok' : 'muted'}>
                      {VERSION_LABELS[group.version_tag] ?? group.version_tag}
                    </MfBadge>
                    {hasMultiple && (
                      <MfBadge size="sm" tone="muted">
                        {group.variants.length} 源
                      </MfBadge>
                    )}
                  </div>
                  <div className="text-xs truncate tabular-nums mt-0.5" style={{ color: 'var(--mf-muted)' }}>
                    {group.artist} · {group.album || '未知专辑'} · {formatDurationMs(group.duration_ms)}
                  </div>
                  {primary.qualities.length > 0 && (
                    <div className="flex items-center gap-1 mt-1.5 flex-wrap">
                      {primary.qualities.map(q => (
                        <MfBadge key={q.quality} size="sm" tone={q.verified ? 'info' : 'muted'}>
                          {q.quality.toUpperCase()}
                        </MfBadge>
                      ))}
                    </div>
                  )}
                </div>
              </div>

              <div className="flex items-center gap-1.5 flex-nowrap flex-none">
                <MfButton
                  size="xs"
                  variant={isPlaying ? 'primary' : 'default'}
                  leftIcon={<Play size={13} />}
                  disabled={busy}
                  onClick={() => onPlay(primary, bestQuality)}
                >
                  {isPlaying ? '播放中' : '播放'}
                </MfButton>
                <button
                  type="button"
                  className="mf-icon-btn sm"
                  disabled={busy}
                  aria-label="下载"
                  title="下载"
                  onClick={() => onOpenDownload(primary)}
                >
                  <Download size={14} />
                </button>
              </div>
            </div>

            {hasMultiple && isExpanded && (
              <div
                className="flex flex-col gap-1.5 mt-2.5 pt-2.5 border-t"
                style={{ borderColor: 'var(--mf-border)' }}
              >
                {group.variants.map(variant => {
                  const vq = preferredQuality(variant)
                  return (
                    <div key={variant.track_id} className="flex items-center justify-between flex-wrap gap-2 pl-7">
                      <div className="flex items-center gap-2 flex-wrap">
                        <MfBadge size="sm" tone="muted">
                          {PLATFORM_NAMES[variant.platform] ?? variant.platform}
                        </MfBadge>
                        <code
                          className="text-xs px-1.5 py-0.5 rounded"
                          style={{
                            fontFamily: 'var(--mf-mono)',
                            background: 'var(--mf-card)',
                            border: '1px solid var(--mf-border)',
                            color: 'var(--mf-ink)',
                          }}
                        >
                          {variant.track_id}
                        </code>
                        <span className="text-xs" style={{ color: 'var(--mf-muted)' }}>
                          {variant.qualities.map(q => q.quality.toUpperCase()).join(' / ')}
                        </span>
                      </div>
                      <div className="flex items-center gap-1.5">
                        <MfButton size="xs" variant="ghost" disabled={busy} onClick={() => onPlay(variant, vq)}>
                          播放
                        </MfButton>
                        <MfButton size="xs" variant="ghost" disabled={busy} onClick={() => onOpenDownload(variant)}>
                          下载
                        </MfButton>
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
