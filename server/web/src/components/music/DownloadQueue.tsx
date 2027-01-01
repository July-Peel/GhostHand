import { Pause, Play, X } from 'lucide-react'
import type { MusicDownloadJob } from '../../services/music'
import { formatBytes } from '../../services/music'
import { MfAlert, MfBadge, MfProgress } from '../../ui/Primitives'

const STATE_LABELS: Record<MusicDownloadJob['state'], string> = {
  queued: '排队中',
  resolving: '解析中',
  downloading: '下载中',
  verifying: '校验中',
  paused: '已暂停',
  waiting_network: '等待网络',
  succeeded: '已完成',
  failed: '失败',
  cancelled: '已取消',
  unknown: '待确认',
}

const STATE_TONES: Record<MusicDownloadJob['state'], 'ok' | 'warn' | 'danger' | 'info' | 'muted'> = {
  queued: 'muted',
  resolving: 'info',
  downloading: 'info',
  verifying: 'info',
  paused: 'warn',
  waiting_network: 'warn',
  succeeded: 'ok',
  failed: 'danger',
  cancelled: 'muted',
  unknown: 'warn',
}

export function DownloadQueue({
  jobs,
  canManage,
  busy,
  onManage,
}: {
  deviceName: string
  jobs: MusicDownloadJob[]
  canManage: boolean
  busy: boolean
  onManage: (jobId: string, action: 'download.pause' | 'download.resume' | 'download.cancel') => void
}) {
  if (jobs.length === 0) {
    return (
      <div className="text-[13px] text-center py-4" style={{ color: 'var(--mf-muted)' }}>
        暂无下载任务
      </div>
    )
  }

  return (
    <div className="flex flex-col gap-2" role="list" aria-label="设备下载队列">
      {jobs.map(job => {
        const pct = job.total_bytes && job.total_bytes > 0
          ? Math.min(100, Math.round((job.received_bytes / job.total_bytes) * 100))
          : null
        const resumable = job.state === 'paused' || job.state === 'failed' || job.state === 'waiting_network'
        const active = job.state === 'queued' || job.state === 'resolving' || job.state === 'downloading'

        return (
          <div key={job.job_id} className="mf-card-subtle !p-3 flex flex-col gap-1.5" role="listitem">
            <div className="flex items-center justify-between flex-wrap gap-2">
              <div className="flex items-center gap-1.5 min-w-0 flex-1">
                <span className="text-[13.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
                  {job.title}
                </span>
                <span className="text-xs truncate" style={{ color: 'var(--mf-muted)' }}>
                  {job.artist}
                </span>
                <MfBadge size="sm" tone={STATE_TONES[job.state]}>
                  {STATE_LABELS[job.state]}
                </MfBadge>
              </div>

              {canManage && (active || resumable) && (
                <div className="flex items-center gap-1 flex-none">
                  {active && (
                    <button
                      type="button"
                      className="mf-icon-btn sm ghost"
                      title="暂停"
                      aria-label="暂停"
                      disabled={busy}
                      onClick={() => onManage(job.job_id, 'download.pause')}
                    >
                      <Pause size={14} />
                    </button>
                  )}
                  {resumable && (
                    <button
                      type="button"
                      className="mf-icon-btn sm ghost"
                      title="恢复"
                      aria-label="恢复"
                      disabled={busy}
                      onClick={() => onManage(job.job_id, 'download.resume')}
                    >
                      <Play size={14} />
                    </button>
                  )}
                  {job.state !== 'failed' && (
                    <button
                      type="button"
                      className="mf-icon-btn sm ghost"
                      style={{ color: 'var(--mf-danger-fg)' }}
                      title="取消"
                      aria-label="取消"
                      disabled={busy}
                      onClick={() => onManage(job.job_id, 'download.cancel')}
                    >
                      <X size={14} />
                    </button>
                  )}
                </div>
              )}
            </div>

            <div className="flex items-center justify-between flex-wrap gap-2 text-xs" style={{ color: 'var(--mf-muted)' }}>
              <span>
                {job.save_dir || '默认目录'} · {job.requested_quality.toUpperCase()}
                {job.actual_quality && ` → ${job.actual_quality.toUpperCase()}`}
                {job.include_lyric ? ' · 歌词' : ''}
              </span>
              <span className="tabular-nums">
                {pct !== null
                  ? `${pct}% (${formatBytes(job.received_bytes)} / ${formatBytes(job.total_bytes!)})`
                  : formatBytes(job.received_bytes)}
              </span>
            </div>

            {pct !== null && active && <MfProgress value={pct} tone="accent" />}

            {job.state === 'succeeded' && job.saved_path && (
              <code
                className="block text-xs rounded-md px-2 py-1 break-all"
                style={{
                  fontFamily: 'var(--mf-mono)',
                  background: 'var(--mf-card)',
                  border: '1px solid var(--mf-border)',
                  color: 'var(--mf-ink)',
                }}
              >
                {job.saved_path}
              </code>
            )}
            {job.lyric_warning && (
              <div className="text-xs" style={{ color: 'var(--mf-warn-fg)' }}>
                {job.lyric_warning}
              </div>
            )}
            {job.error_reason && (
              <MfAlert tone="danger" className="py-1.5 text-xs">
                {job.error_reason}
              </MfAlert>
            )}
          </div>
        )
      })}
    </div>
  )
}
