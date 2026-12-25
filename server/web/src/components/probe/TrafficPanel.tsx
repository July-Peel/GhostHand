import { Paper, SimpleGrid, Stack, Text } from '@mantine/core'
import type { HostHistoryPoint, HostSnapshot } from '../../services/probes'
import { bpsToMBps } from '../../services/probes'

function formatMBps(bps: number | null | undefined): string {
  const val = bpsToMBps(bps)
  if (val === null) return '—'
  return `${val.toFixed(2)} MB/s`
}

function formatGiB(bytesStr: string | null | undefined): string {
  if (!bytesStr) return '—'
  const num = Number(bytesStr)
  if (!Number.isFinite(num)) return bytesStr + ' B'
  return `${(num / (1024 ** 3)).toFixed(2)} GiB`
}

export function TrafficPanel({
  latest,
  points,
}: {
  latest: HostSnapshot | null
  points: HostHistoryPoint[]
}) {
  function peak(field: 'rx_bps' | 'tx_bps') {
    return points.reduce<number | null>((max, point) => {
      const rate = point[field]
      return rate !== null && Number.isFinite(rate) && (max === null || rate > max) ? rate : max
    }, null)
  }

  const items: [string, string][] = [
    ['当前下行', formatMBps(latest?.rx_bps)],
    ['当前上行', formatMBps(latest?.tx_bps)],
    ['峰值下行', formatMBps(peak('rx_bps'))],
    ['峰值上行', formatMBps(peak('tx_bps'))],
    ['累计接收', formatGiB(latest?.rx_total_bytes)],
    ['累计发送', formatGiB(latest?.tx_total_bytes)],
  ]

  return (
    <Paper withBorder p="md" radius="md">
      <Stack gap="sm">
        <Text fw={600} size="sm">网络吞吐</Text>
        <SimpleGrid cols={{ base: 2, sm: 3 }} spacing="xs">
          {items.map(([k, v]) => (
            <Stack key={k} gap={2}>
              <Text size="xs" c="dimmed">{k}</Text>
              <Text size="sm" fw={600} className="tabular-nums">{v}</Text>
            </Stack>
          ))}
        </SimpleGrid>
      </Stack>
    </Paper>
  )
}
