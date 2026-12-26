import { useEffect, useRef, useState } from 'react'
import { ActionIcon, Alert, Badge, Box, Group, Paper, Select, Slider, Stack, Text } from '@mantine/core'
import { Pause, Play, Square, Volume2 } from 'lucide-react'
import type { DevicePlaybackState } from '../../services/music'
import { formatDurationMs } from '../../services/music'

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

const PLAYBACK_COLORS: Record<DevicePlaybackState['status'], string> = {
  idle: 'gray',
  resolving: 'indigo',
  buffering: 'indigo',
  playing: 'teal',
  paused: 'yellow',
  ended: 'gray',
  failed: 'red',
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
      <Paper withBorder p="sm" radius="md">
        <Text size="xs" c="dimmed">{deviceName} · 当前无播放</Text>
      </Paper>
    )
  }

  const evidenceText = playback.quality_evidence === 'verified' ? '实测' : playback.quality_evidence === 'estimated' ? '估算' : ''
  const seekVal = draft?.action === 'seek' ? draft.value : playback.position_ms
  const volVal = draft?.action === 'volume' ? draft.value : playback.volume_pct

  return (
    <Paper withBorder p="sm" radius="md" aria-label={`${deviceName} 播放控制`}>
      <Stack gap="xs">
        <Group justify="space-between" wrap="wrap" gap="sm">
          <Box miw={0} flex={1}>
            <Group gap="xs" wrap="nowrap">
              <Text fw={600} size="sm" truncate>{playback.title}</Text>
              <Badge size="xs" color={PLAYBACK_COLORS[playback.status]}>
                {PLAYBACK_LABELS[playback.status]}
              </Badge>
            </Group>
            <Text size="xs" c="dimmed" truncate className="tabular-nums">
              {playback.artist} · {formatDurationMs(seekVal)} / {formatDurationMs(playback.duration_ms)}
              {playback.format && ` · ${playback.format.toUpperCase()}`}
              {playback.actual_quality && ` · ${playback.actual_quality}${evidenceText ? ` (${evidenceText}${playback.bitrate_kbps ? ` ${playback.bitrate_kbps}k` : ''})` : ''}`}
            </Text>
          </Box>

          <Group gap="xs" wrap="nowrap">
            {playback.status === 'playing' ? (
              <ActionIcon variant="filled" size="md" disabled={busy} aria-label="暂停" onClick={() => onControl('pause')}>
                <Pause size={15} />
              </ActionIcon>
            ) : (
              <ActionIcon variant="filled" size="md" disabled={busy || playback.status !== 'paused'} aria-label="继续" onClick={() => onControl('resume')}>
                <Play size={15} />
              </ActionIcon>
            )}
            <ActionIcon variant="default" size="md" disabled={busy} aria-label="停止" onClick={() => onControl('stop')}>
              <Square size={14} />
            </ActionIcon>
            <Group gap={6} w={120} wrap="nowrap">
              <Volume2 size={15} color="var(--mantine-color-dimmed)" />
              <Slider
                flex={1}
                size="xs"
                min={0}
                max={100}
                disabled={busy}
                aria-label="播放音量"
                value={volVal}
                onChange={v => adjust('volume', v)}
              />
            </Group>
            <Select
              size="xs"
              w={140}
              aria-label="跑马灯模式"
              disabled={busy}
              value={playback.marquee_mode || 'flash_then_banner'}
              data={MARQUEE_OPTIONS}
              onChange={v => v && onControl('marquee', { marquee_mode: v })}
            />
          </Group>
        </Group>

        {playback.duration_ms > 0 && (
          <Slider
            size="xs"
            min={0}
            max={playback.duration_ms}
            step={1000}
            label={formatDurationMs}
            aria-label="播放进度"
            disabled={busy || playback.status === 'failed' || playback.status === 'ended'}
            value={seekVal}
            onChange={v => adjust('seek', v)}
          />
        )}

        {playback.failover_reason && <Text size="xs" c="dimmed">{playback.failover_reason}</Text>}
        {playback.error_reason && <Alert color="red" variant="light" py={6}>{playback.error_reason}</Alert>}
      </Stack>
    </Paper>
  )
}
