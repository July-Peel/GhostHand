import { Pause, Play, X } from 'lucide-react'
import type { MusicDownloadJob } from '../../services/music'
import { formatBytes } from '../../services/music'

const STATE_LABELS: Record<MusicDownloadJob['state'], string> = {
  queued: '排队中',
  resolving: '解析中',
  downloading: '下载中',
  verifying: '校验完整性',
  paused: '已暂停',
  succeeded: '已完成',
  failed: '失败',
  cancelled: '已取消',
  unknown: '结果待确认',
}

export function DownloadQueue({
  deviceName,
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
    return <p className="probe-empty-note">设备「{deviceName}」暂无下载任务。</p>
  }

  return (
    <div className="download-queue-list" role="list" aria-label="设备下载队列">
      {jobs.map(job => {
        const pct = job.total_bytes && job.total_bytes > 0
          ? Math.min(100, Math.round((job.received_bytes / job.total_bytes) * 100))
          : null
        const resumable = job.state === 'paused' || job.state === 'failed'
        const active = job.state === 'queued' || job.state === 'resolving' || job.state === 'downloading'
        return (
          <div key={job.job_id} className="download-job-card" role="listitem">
            <div className="download-job-head">
              <div>
                <strong>{job.title}</strong>
                <span className="download-job-artist"> · {job.artist}</span>
              </div>
              <span className={'player-status-pill status-' + job.state}>{STATE_LABELS[job.state]}</span>
            </div>
            <p className="download-job-meta">
              目标目录：{job.save_dir || '设备默认目录'} · 请求音质：{job.requested_quality}
              {job.actual_quality && ` → 实际：${job.actual_quality}`}
              {job.include_lyric ? ' · 含歌词' : ''}
            </p>
            <p className="download-job-progress">
              {pct !== null
                ? `${pct}%（${formatBytes(job.received_bytes)} / ${formatBytes(job.total_bytes!)}）`
                : `已接收 ${formatBytes(job.received_bytes)}`}
            </p>
            {job.state === 'succeeded' && job.saved_path && (
              <p className="download-job-path">
                已保存至设备路径：<code>{job.saved_path}</code>
                {job.verified_sha256 && ` · 校验 ${job.verified_sha256}`}
              </p>
            )}
            {job.lyric_warning && (
              <p className="target-retire-notice" role="status">歌词警告：{job.lyric_warning}</p>
            )}
            {job.error_reason && (
              <p className="inline-error" role="alert">{job.error_reason}</p>
            )}
            {canManage && (active || resumable) && (
              <div className="agent-actions">
                {active && (
                  <button type="button" className="text-button" disabled={busy} onClick={() => onManage(job.job_id, 'download.pause')}>
                    <Pause size={13} /> 暂停
                  </button>
                )}
                {resumable && (
                  <button type="button" className="text-button" disabled={busy} onClick={() => onManage(job.job_id, 'download.resume')}>
                    <Play size={13} /> 恢复
                  </button>
                )}
                {job.state !== 'failed' && (
                  <button type="button" className="text-button" disabled={busy} onClick={() => onManage(job.job_id, 'download.cancel')}>
                    <X size={13} /> 取消
                  </button>
                )}
              </div>
            )}
          </div>
        )
      })}
    </div>
  )
}
