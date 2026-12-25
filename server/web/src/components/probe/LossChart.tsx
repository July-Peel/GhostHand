import { useMemo } from 'react'
import { Stack, Text } from '@mantine/core'
import { BarChart } from '@mantine/charts'
import type { TcpHistoryPoint } from '../../services/probes'

const hmFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
const mdHmFmt = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false })

export function LossChart({
  points,
  from,
  to,
}: {
  points: TcpHistoryPoint[]
  from?: number
  to?: number
}) {
  const data = useMemo(() => {
    const start = typeof from === 'number' ? from : (points[0]?.ts ?? 0)
    const end = typeof to === 'number' ? to : (points[points.length - 1]?.ts ?? start + 1)
    const spanMs = Math.max(1, end - start)
    return points.map(p => ({
      time: spanMs > 36 * 3_600_000 ? mdHmFmt.format(p.ts) : hmFmt.format(p.ts),
      loss: p.timeout_rate_pct !== null && p.connection_n > 0
        ? Math.round(Math.max(0, Math.min(100, p.timeout_rate_pct)) * 10) / 10
        : null,
    }))
  }, [points, from, to])

  if (data.length === 0) return null

  return (
    <Stack gap="xs">
      <Text size="xs" fw={600} c="dimmed">TCP 超时率 (%)</Text>
      <BarChart
        h={130}
        data={data}
        dataKey="time"
        series={[{ name: 'loss', label: '超时率', color: 'orange.6' }]}
        unit="%"
        gridAxis="y"
        yAxisProps={{ domain: [0, 100] }}
        tooltipAnimationDuration={120}
      />
    </Stack>
  )
}
