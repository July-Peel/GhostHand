import { useState } from 'react'
import { ActionIcon, Badge, Box, Button, Code, Collapse, Group, Paper, Stack, Text } from '@mantine/core'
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
    return <Text size="sm" c="dimmed" ta="center" py="lg">输入歌手或歌名搜索</Text>
  }

  return (
    <Stack gap="xs" role="list" aria-label="搜索结果">
      {groups.map(group => {
        const primary = group.variants[0]
        const isExpanded = Boolean(expanded[group.group_key])
        const hasMultiple = group.variants.length > 1
        const bestQuality: MusicQuality = preferredQuality(primary)
        const isPlaying = playingTrackId === primary.track_id

        return (
          <Paper key={group.group_key} withBorder p="xs" radius="sm" role="listitem">
            <Group justify="space-between" wrap="nowrap" gap="sm" align="center">
              <Group gap="xs" wrap="nowrap" miw={0} flex={1}>
                <ActionIcon
                  variant="subtle"
                  color="gray"
                  size="sm"
                  disabled={!hasMultiple}
                  aria-expanded={isExpanded}
                  aria-label="展开多平台"
                  onClick={() => setExpanded(prev => ({ ...prev, [group.group_key]: !prev[group.group_key] }))}
                >
                  {hasMultiple ? (isExpanded ? <ChevronDown size={15} /> : <ChevronRight size={15} />) : null}
                </ActionIcon>

                <Box miw={0} flex={1}>
                  <Group gap={6} wrap="wrap">
                    <Text size="sm" fw={600} truncate>{group.title}</Text>
                    <Badge size="xs" variant="light" color={group.version_tag === 'original' ? 'teal' : 'gray'}>
                      {VERSION_LABELS[group.version_tag] ?? group.version_tag}
                    </Badge>
                    {hasMultiple && <Badge size="xs" variant="default">{group.variants.length} 源</Badge>}
                  </Group>
                  <Text size="xs" c="dimmed" truncate className="tabular-nums">
                    {group.artist} · {group.album || '未知专辑'} · {formatDurationMs(group.duration_ms)}
                  </Text>
                  {primary.qualities.length > 0 && (
                    <Group gap={4} mt={4} wrap="wrap">
                      {primary.qualities.map(q => (
                        <Badge key={q.quality} size="xs" variant={q.verified ? 'light' : 'outline'} color={q.verified ? 'indigo' : 'gray'}>
                          {q.quality.toUpperCase()}
                        </Badge>
                      ))}
                    </Group>
                  )}
                </Box>
              </Group>

              <Group gap={6} wrap="nowrap" style={{ flexShrink: 0 }}>
                <Button
                  size="compact-xs"
                  variant={isPlaying ? 'filled' : 'light'}
                  leftSection={<Play size={13} />}
                  disabled={busy}
                  onClick={() => onPlay(primary, bestQuality)}
                >
                  {isPlaying ? '播放中' : '播放'}
                </Button>
                <ActionIcon
                  variant="default"
                  size="sm"
                  disabled={busy}
                  aria-label="下载"
                  onClick={() => onOpenDownload(primary)}
                >
                  <Download size={14} />
                </ActionIcon>
              </Group>
            </Group>

            {hasMultiple && (
              <Collapse expanded={isExpanded}>
                <Stack gap={6} mt="xs" pt="xs" style={{ borderTop: '1px solid var(--mantine-color-default-border)' }}>
                  {group.variants.map(variant => {
                    const vq = preferredQuality(variant)
                    return (
                      <Group key={variant.track_id} justify="space-between" wrap="wrap" gap="xs" pl="lg">
                        <Group gap="xs" wrap="wrap">
                          <Badge size="xs" variant="default">{PLATFORM_NAMES[variant.platform] ?? variant.platform}</Badge>
                          <Code fz="xs">{variant.track_id}</Code>
                          <Text size="xs" c="dimmed">
                            {variant.qualities.map(q => q.quality.toUpperCase()).join(' / ')}
                          </Text>
                        </Group>
                        <Group gap={6}>
                          <Button size="compact-xs" variant="subtle" disabled={busy} onClick={() => onPlay(variant, vq)}>播放</Button>
                          <Button size="compact-xs" variant="subtle" color="gray" disabled={busy} onClick={() => onOpenDownload(variant)}>下载</Button>
                        </Group>
                      </Group>
                    )
                  })}
                </Stack>
              </Collapse>
            )}
          </Paper>
        )
      })}
    </Stack>
  )
}
