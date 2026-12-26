import { ActionIcon, Alert, Badge, Code, Group, Paper, Progress, Stack, Text, Tooltip } from '@mantine/core'
import { Pause, Play, X } from 'lucide-react'
import type { MusicDownloadJob } from '../../services/music'
import { formatBytes } from '../../services/music'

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

const STATE_COLORS: Record<MusicDownloadJob['state'], string> = {
  queued: 'gray',
  resolving: 'indigo',
  downloading: 'indigo',
  verifying: 'indigo',
  paused: 'yellow',
  waiting_network: 'yellow',
  succeeded: 'teal',
  failed: 'red',
  cancelled: 'gray',
  unknown: 'yellow',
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
    return <Text size="sm" c="dimmed" ta="center" py="md">暂无下载任务</Text>
  }

  return (
    <Stack gap="xs" role="list" aria-label="设备下载队列">
      {jobs.map(job => {
        const pct = job.total_bytes && job.total_bytes > 0
          ? Math.min(100, Math.round((job.received_bytes / job.total_bytes) * 100))
          : null
        const resumable = job.state === 'paused' || job.state === 'failed' || job.state === 'waiting_network'
        const active = job.state === 'queued' || job.state === 'resolving' || job.state === 'downloading'

        return (
          <Paper key={job.job_id} withBorder p="xs" radius="sm" role="listitem">
            <Stack gap={6}>
              <Group justify="space-between" wrap="wrap" gap="xs">
                <Group gap={6} miw={0} flex={1}>
                  <Text size="sm" fw={600} truncate>{job.title}</Text>
                  <Text size="xs" c="dimmed" truncate>{job.artist}</Text>
                  <Badge size="xs" color={STATE_COLORS[job.state]}>{STATE_LABELS[job.state]}</Badge>
                </Group>

                {canManage && (active || resumable) && (
                  <Group gap={4}>
                    {active && (
                      <Tooltip label="暂停">
                        <ActionIcon size="sm" variant="subtle" disabled={busy} onClick={() => onManage(job.job_id, 'download.pause')}>
                          <Pause size={14} />
                        </ActionIcon>
                      </Tooltip>
                    )}
                    {resumable && (
                      <Tooltip label="恢复">
                        <ActionIcon size="sm" variant="subtle" disabled={busy} onClick={() => onManage(job.job_id, 'download.resume')}>
                          <Play size={14} />
                        </ActionIcon>
                      </Tooltip>
                    )}
                    {job.state !== 'failed' && (
                      <Tooltip label="取消">
                        <ActionIcon size="sm" variant="subtle" color="red" disabled={busy} onClick={() => onManage(job.job_id, 'download.cancel')}>
                          <X size={14} />
                        </ActionIcon>
                      </Tooltip>
                    )}
                  </Group>
                )}
              </Group>

              <Group justify="space-between" gap="xs" wrap="wrap">
                <Text size="xs" c="dimmed">
                  {job.save_dir || '默认目录'} · {job.requested_quality.toUpperCase()}
                  {job.actual_quality && ` → ${job.actual_quality.toUpperCase()}`}
                  {job.include_lyric ? ' · 歌词' : ''}
                </Text>
                <Text size="xs" c="dimmed" className="tabular-nums">
                  {pct !== null
                    ? `${pct}% (${formatBytes(job.received_bytes)} / ${formatBytes(job.total_bytes!)})`
                    : formatBytes(job.received_bytes)}
                </Text>
              </Group>

              {pct !== null && active && <Progress value={pct} size="xs" animated />}

              {job.state === 'succeeded' && job.saved_path && (
                <Code fz="xs" style={{ wordBreak: 'break-all' }}>{job.saved_path}</Code>
              )}
              {job.lyric_warning && <Text size="xs" c="yellow">{job.lyric_warning}</Text>}
              {job.error_reason && <Alert color="red" variant="light" py={4}>{job.error_reason}</Alert>}
            </Stack>
          </Paper>
        )
      })}
    </Stack>
  )
}
