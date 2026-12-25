import { useEffect, useMemo, useState } from 'react'
import { Box, Button, Group, RangeSlider, SegmentedControl, Stack, Switch, Text } from '@mantine/core'
import { LineChart } from '@mantine/charts'
import type { DeviceTcpSeries, ProbeWindowKey, TcpHistoryPoint } from '../../services/probes'

const RANGE_OPTIONS: { value: ProbeWindowKey; label: string }[] = [
  { value: '1h', label: '1小时' },
  { value: '6h', label: '6小时' },
  { value: '24h', label: '1天' },
  { value: '7d', label: '7天' },
  { value: '30d', label: '30天' },
]

const hmFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
const mdHmFmt = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false })

function formatTime(ts: number, spanMs: number): string {
  return spanMs > 36 * 3_600_000 ? mdHmFmt.format(ts) : hmFmt.format(ts)
}

function smoothSeriesMs(points: TcpHistoryPoint[]): (number | null)[] {
  const raw = points.map(p => (p.avg_latency_us !== null ? p.avg_latency_us / 1000 : null))
  if (raw.length < 3) return raw

  const despiked = raw.map((val, idx) => {
    if (val === null) return null
    const prev = idx > 0 ? raw[idx - 1] : null
    const next = idx + 1 < raw.length ? raw[idx + 1] : null
    if (prev !== null && next !== null) {
      return [prev, val, next].sort((a, b) => a - b)[1]
    }
    return val
  })

  const alpha = 0.28
  const smoothed: (number | null)[] = new Array(despiked.length).fill(null)
  let ema: number | null = null
  for (let i = 0; i < despiked.length; i++) {
    const v = despiked[i]
    if (v === null) {
      ema = null
      smoothed[i] = null
    } else if (ema === null) {
      ema = v
      smoothed[i] = v
    } else {
      ema = alpha * v + (1 - alpha) * ema
      smoothed[i] = ema
    }
  }
  return smoothed
}

export function MultiLatencyChart({
  data,
  windowKey,
  onChangeWindow,
  initialFocusTargetId,
}: {
  data: DeviceTcpSeries
  windowKey: ProbeWindowKey
  onChangeWindow: (next: ProbeWindowKey) => void
  initialFocusTargetId?: string | null
}) {
  const [despike, setDespike] = useState(false)
  const [hiddenIds, setHiddenIds] = useState<Record<string, boolean>>({})
  const [zoom, setZoom] = useState<[number, number]>([0, 100])

  useEffect(() => {
    setZoom([0, 100])
  }, [data.device_id, windowKey])

  const visibleSeries = useMemo(
    () => data.series.filter(s => !hiddenIds[s.target_id]),
    [data.series, hiddenIds],
  )

  const [viewFrom, viewTo] = useMemo(() => {
    const fullSpan = Math.max(1, data.to - data.from)
    const from = Math.round(data.from + (zoom[0] / 100) * fullSpan)
    const to = Math.round(data.from + (zoom[1] / 100) * fullSpan)
    return [from, Math.max(from + 1, to)]
  }, [data.from, data.to, zoom])

  const chartData = useMemo(() => {
    const span = Math.max(1, viewTo - viewFrom)
    const bucketMap = new Map<number, Record<string, string | number | null>>()

    for (const s of visibleSeries) {
      const vals = despike
        ? smoothSeriesMs(s.points)
        : s.points.map(p => (p.avg_latency_us !== null ? p.avg_latency_us / 1000 : null))

      for (let i = 0; i < s.points.length; i++) {
        const ts = s.points[i].ts
        if (ts < viewFrom || ts > viewTo) continue
        const bucketTs = Math.round(ts / 1000) * 1000
        let row = bucketMap.get(bucketTs)
        if (!row) {
          row = { ts: bucketTs, time: formatTime(bucketTs, span) }
          bucketMap.set(bucketTs, row)
        }
        const v = vals[i]
        row[s.target_id] = v !== null && Number.isFinite(v) ? Math.round(v * 10) / 10 : null
      }
    }

    return Array.from(bucketMap.entries())
      .sort((a, b) => a[0] - b[0])
      .map(([, row]) => row)
  }, [visibleSeries, viewFrom, viewTo, despike])

  const seriesConfig = useMemo(
    () => visibleSeries.map(item => ({
      name: item.target_id,
      label: item.label,
      color: item.color || 'indigo.6',
    })),
    [visibleSeries],
  )

  return (
    <Stack gap="sm">
      <Group justify="space-between" wrap="wrap" gap="xs">
        <Box style={{ overflowX: 'auto', maxWidth: '100%' }}>
          <SegmentedControl
            size="xs"
            value={windowKey}
            onChange={v => onChangeWindow(v as ProbeWindowKey)}
            data={RANGE_OPTIONS}
          />
        </Box>
        <Switch size="xs" label="削峰平滑" checked={despike} onChange={e => setDespike(e.currentTarget.checked)} />
      </Group>

      {data.series.length === 0 ? (
        <Text size="sm" c="dimmed" ta="center" py="xl">暂无监测数据</Text>
      ) : chartData.length === 0 ? (
        <Text size="sm" c="dimmed" ta="center" py="xl">当前时间范围内无采样</Text>
      ) : (
        <LineChart
          h={280}
          data={chartData}
          dataKey="time"
          series={seriesConfig}
          curveType="monotone"
          connectNulls={false}
          withDots={false}
          unit=" ms"
          gridAxis="xy"
          strokeWidth={2}
          tooltipAnimationDuration={120}
        />
      )}

      {data.series.length > 0 && (
        <RangeSlider
          size="xs"
          min={0}
          max={100}
          minRange={5}
          label={null}
          value={zoom}
          onChange={setZoom}
          aria-label="时间范围缩放"
        />
      )}

      {data.series.length > 0 && (
        <Group gap={6} wrap="wrap">
          {data.series.map(item => {
            const hidden = Boolean(hiddenIds[item.target_id])
            const lossPct = item.summary.failure_rate_pct ?? item.summary.timeout_rate_pct
            const focused = initialFocusTargetId === item.target_id
            return (
              <Button
                key={item.target_id}
                size="compact-xs"
                variant={focused ? 'light' : 'default'}
                style={{ opacity: hidden ? 0.45 : 1 }}
                leftSection={
                  <Box w={10} h={3} style={{ borderRadius: 2, background: item.color }} />
                }
                onClick={() => setHiddenIds(prev => ({ ...prev, [item.target_id]: !prev[item.target_id] }))}
              >
                {item.label}
                {lossPct !== null && lossPct !== undefined && lossPct > 0 ? ` · 丢${Math.round(lossPct)}%` : ''}
              </Button>
            )
          })}
        </Group>
      )}
    </Stack>
  )
}
