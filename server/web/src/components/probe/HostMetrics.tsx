import { Card, Paper, Progress, SimpleGrid, Stack, Text } from '@mantine/core'
import type { HostMetricsHistory, HostSnapshot } from '../../services/probes'
import { TrafficPanel } from './TrafficPanel'

function formatGiBPair(usedStr: string | null | undefined, totalStr: string | null | undefined): { pct: number | null; text: string } {
  if (!usedStr || !totalStr) return { pct: null, text: '—' }
  const used = Number(usedStr)
  const total = Number(totalStr)
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return { pct: null, text: '—' }
  const pct = (used / total) * 100
  return {
    pct,
    text: `${(used / (1024 ** 3)).toFixed(1)} / ${(total / (1024 ** 3)).toFixed(1)} GiB`,
  }
}

function formatUptime(sec: number | null | undefined): string {
  if (sec === null || sec === undefined || !Number.isFinite(sec)) return '—'
  const h = Math.floor(sec / 3600)
  const m = Math.floor((sec % 3600) / 60)
  return `${h} 小时 ${m} 分`
}

export function HostMetrics({
  hostEnabled,
  hostSupported,
  latest,
  history,
}: {
  hostEnabled: boolean
  hostSupported: boolean
  latest: HostSnapshot | null
  history: HostMetricsHistory | null
}) {
  if (!hostSupported) {
    return <Card padding="md"><Text size="sm" c="dimmed">设备不支持主机资源采样</Text></Card>
  }
  if (!hostEnabled) {
    return <Card padding="md"><Text size="sm" c="dimmed">请在上方开启「主机资源采样」</Text></Card>
  }

  const cpuPct = latest?.cpu_pct !== null && latest?.cpu_pct !== undefined ? latest.cpu_pct : null
  const mem = formatGiBPair(latest?.mem_used_bytes, latest?.mem_total_bytes)
  const disk = formatGiBPair(latest?.disk_used_bytes, latest?.disk_total_bytes)

  return (
    <Stack gap="md">
      <SimpleGrid cols={{ base: 2, sm: 4 }} spacing="sm">
        <Paper withBorder p="sm" radius="md">
          <Stack gap={6}>
            <Text size="xs" c="dimmed">CPU</Text>
            <Text size="lg" fw={700} className="tabular-nums">{cpuPct !== null ? `${cpuPct.toFixed(1)}%` : '—'}</Text>
            <Progress value={cpuPct ?? 0} size="xs" color={(cpuPct ?? 0) > 85 ? 'red' : 'indigo'} />
          </Stack>
        </Paper>

        <Paper withBorder p="sm" radius="md">
          <Stack gap={6}>
            <Text size="xs" c="dimmed">内存</Text>
            <Text size="lg" fw={700} className="tabular-nums">{mem.pct !== null ? `${mem.pct.toFixed(0)}%` : '—'}</Text>
            <Progress value={mem.pct ?? 0} size="xs" color="teal" />
            <Text size="11px" c="dimmed" className="tabular-nums">{mem.text}</Text>
          </Stack>
        </Paper>

        <Paper withBorder p="sm" radius="md">
          <Stack gap={6}>
            <Text size="xs" c="dimmed">磁盘</Text>
            <Text size="lg" fw={700} className="tabular-nums">{disk.pct !== null ? `${disk.pct.toFixed(0)}%` : '—'}</Text>
            <Progress value={disk.pct ?? 0} size="xs" color="blue" />
            <Text size="11px" c="dimmed" className="tabular-nums">{disk.text}</Text>
          </Stack>
        </Paper>

        <Paper withBorder p="sm" radius="md">
          <Stack gap={6}>
            <Text size="xs" c="dimmed">运行时长</Text>
            <Text size="lg" fw={700} className="tabular-nums">{formatUptime(latest?.uptime_s)}</Text>
            <Text size="11px" c="dimmed">周期 {latest ? `${Math.round(latest.period_ms / 1000)}s` : '—'}</Text>
          </Stack>
        </Paper>
      </SimpleGrid>

      <TrafficPanel latest={latest} points={history?.points ?? []} />
    </Stack>
  )
}
