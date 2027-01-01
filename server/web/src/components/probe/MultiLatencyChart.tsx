import { useEffect, useMemo, useRef, useState } from 'react'
import type { KeyboardEvent, PointerEvent } from 'react'
import { CartesianGrid, Line, LineChart, ResponsiveContainer, Tooltip, XAxis, YAxis } from 'recharts'
import type { DeviceTcpSeries, ProbeWindowKey, TcpHistoryPoint } from '../../services/probes'
import { useMaofanTheme } from '../../theme'
import { MfButton, MfSegmented, MfSwitch } from '../../ui/Primitives'

const RANGE_OPTIONS: { value: ProbeWindowKey; label: string }[] = [
  { value: '1h', label: '1小时' },
  { value: '6h', label: '6小时' },
  { value: '24h', label: '1天' },
  { value: '7d', label: '7天' },
  { value: '30d', label: '30天' },
]

const FALLBACK_COLORS = [
  '#18a3ba',
  '#e67e22',
  '#25b865',
  '#38bdf8',
  '#c084fc',
  '#f472b6',
  '#facc15',
  '#60a5fa',
]

const hmFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
const mdHmFmt = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false })

function formatTime(ts: number, spanMs: number): string {
  return spanMs > 36 * 3_600_000 ? mdHmFmt.format(ts) : hmFmt.format(ts)
}

function resolveSeriesColor(color: string | null | undefined, idx: number): string {
  if (color && !color.includes('.')) return color
  return FALLBACK_COLORS[idx % FALLBACK_COLORS.length]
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

function ZoomRangeSlider({
  value,
  minRange = 5,
  onChange,
}: {
  value: [number, number]
  minRange?: number
  onChange: (next: [number, number]) => void
}) {
  const trackRef = useRef<HTMLDivElement>(null)
  const draggingRef = useRef<'start' | 'end' | null>(null)

  function pctFromClientX(clientX: number): number {
    const rect = trackRef.current?.getBoundingClientRect()
    if (!rect || rect.width <= 0) return 0
    const raw = ((clientX - rect.left) / rect.width) * 100
    return Math.round(Math.max(0, Math.min(100, raw)))
  }

  function applyThumb(which: 'start' | 'end', pct: number) {
    if (which === 'start') {
      const nextStart = Math.max(0, Math.min(value[1] - minRange, pct))
      onChange([nextStart, value[1]])
    } else {
      const nextEnd = Math.min(100, Math.max(value[0] + minRange, pct))
      onChange([value[0], nextEnd])
    }
  }

  function onTrackPointerDown(e: PointerEvent<HTMLDivElement>) {
    if (e.button !== 0) return
    const pct = pctFromClientX(e.clientX)
    const distStart = Math.abs(pct - value[0])
    const distEnd = Math.abs(pct - value[1])
    const which: 'start' | 'end' = distStart <= distEnd ? 'start' : 'end'
    draggingRef.current = which
    e.currentTarget.setPointerCapture(e.pointerId)
    applyThumb(which, pct)
  }

  function onTrackPointerMove(e: PointerEvent<HTMLDivElement>) {
    if (!draggingRef.current) return
    applyThumb(draggingRef.current, pctFromClientX(e.clientX))
  }

  function onTrackPointerUp(e: PointerEvent<HTMLDivElement>) {
    if (!draggingRef.current) return
    draggingRef.current = null
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId)
    }
  }

  function onThumbKeyDown(which: 'start' | 'end', e: KeyboardEvent<HTMLDivElement>) {
    const step = e.shiftKey ? 10 : 2
    if (e.key === 'ArrowLeft') {
      e.preventDefault()
      applyThumb(which, (which === 'start' ? value[0] : value[1]) - step)
    } else if (e.key === 'ArrowRight') {
      e.preventDefault()
      applyThumb(which, (which === 'start' ? value[0] : value[1]) + step)
    }
  }

  return (
    <div
      ref={trackRef}
      className="relative h-6 flex items-center select-none cursor-pointer touch-none"
      aria-label="时间范围缩放"
      onPointerDown={onTrackPointerDown}
      onPointerMove={onTrackPointerMove}
      onPointerUp={onTrackPointerUp}
      onPointerCancel={onTrackPointerUp}
    >
      <div
        className="w-full h-1.5 rounded-full relative"
        style={{ background: 'var(--mf-muted-bg)' }}
      >
        <div
          className="absolute top-0 bottom-0 rounded-full"
          style={{
            left: `${value[0]}%`,
            right: `${100 - value[1]}%`,
            background: 'var(--mf-accent)',
          }}
        />
      </div>
      {(['start', 'end'] as const).map(which => {
        const pos = which === 'start' ? value[0] : value[1]
        return (
          <div
            key={which}
            role="slider"
            tabIndex={0}
            aria-label={which === 'start' ? '缩放起点' : '缩放终点'}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={pos}
            onKeyDown={e => onThumbKeyDown(which, e)}
            onPointerDown={e => {
              e.stopPropagation()
              draggingRef.current = which
              trackRef.current?.setPointerCapture(e.pointerId)
            }}
            className="absolute top-1/2 -translate-y-1/2 -translate-x-1/2 w-3.5 h-3.5 rounded-full border-2 shadow-sm cursor-ew-resize"
            style={{
              left: `${pos}%`,
              background: 'var(--mf-card)',
              borderColor: 'var(--mf-accent)',
            }}
          />
        )
      })}
    </div>
  )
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
  const { resolvedDark } = useMaofanTheme()
  const [despike, setDespike] = useState(false)
  const [hiddenIds, setHiddenIds] = useState<Record<string, boolean>>({})
  const [zoom, setZoom] = useState<[number, number]>([0, 100])

  useEffect(() => {
    setZoom([0, 100])
  }, [data.device_id, windowKey])

  const seriesColorMap = useMemo(() => {
    const map = new Map<string, string>()
    data.series.forEach((item, idx) => {
      map.set(item.target_id, resolveSeriesColor(item.color, idx))
    })
    return map
  }, [data.series])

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

  const gridStroke = resolvedDark ? 'rgba(152, 162, 179, 0.14)' : 'rgba(110, 119, 129, 0.16)'
  const tickFill = resolvedDark ? '#98a2b3' : '#6e7781'
  const isZoomed = zoom[0] > 0 || zoom[1] < 100

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between flex-wrap gap-2.5">
        <div className="overflow-x-auto max-w-full">
          <MfSegmented
            value={windowKey}
            onChange={onChangeWindow}
            options={RANGE_OPTIONS}
          />
        </div>
        <div className="flex items-center gap-3">
          {isZoomed && (
            <MfButton size="xs" variant="ghost" onClick={() => setZoom([0, 100])}>
              重置缩放
            </MfButton>
          )}
          <div className="flex items-center gap-2">
            <span className="text-[12.5px] font-medium" style={{ color: 'var(--mf-muted)' }}>
              削峰平滑
            </span>
            <MfSwitch checked={despike} onChange={setDespike} ariaLabel="削峰平滑" />
          </div>
        </div>
      </div>

      {data.series.length === 0 ? (
        <div className="py-12 text-center text-[13px]" style={{ color: 'var(--mf-muted)' }}>
          暂无监测数据
        </div>
      ) : chartData.length === 0 ? (
        <div className="py-12 text-center text-[13px]" style={{ color: 'var(--mf-muted)' }}>
          当前时间范围内无采样
        </div>
      ) : (
        <div className="w-full h-[280px]">
          <ResponsiveContainer width="100%" height="100%">
            <LineChart data={chartData} margin={{ top: 8, right: 12, left: -4, bottom: 2 }}>
              <CartesianGrid stroke={gridStroke} strokeDasharray="3 3" />
              <XAxis
                dataKey="time"
                tick={{ fontSize: 11, fill: tickFill }}
                tickLine={false}
                axisLine={false}
                minTickGap={28}
              />
              <YAxis
                tick={{ fontSize: 11, fill: tickFill }}
                tickLine={false}
                axisLine={false}
                unit=" ms"
                width={56}
              />
              <Tooltip
                animationDuration={120}
                content={({ active, payload, label }) => {
                  if (!active || !payload || payload.length === 0) return null
                  return (
                    <div
                      className="rounded-[11px] border px-3 py-2 text-[12px] tabular-nums min-w-[140px]"
                      style={{
                        background: 'var(--mf-card)',
                        borderColor: 'var(--mf-border)',
                        boxShadow: 'var(--mf-shadow-lg)',
                        color: 'var(--mf-ink)',
                      }}
                    >
                      <div className="font-medium mb-1.5" style={{ color: 'var(--mf-muted)' }}>
                        {String(label ?? '')}
                      </div>
                      <div className="flex flex-col gap-1">
                        {payload.map(entry => (
                          <div key={String(entry.dataKey)} className="flex items-center justify-between gap-4">
                            <span className="inline-flex items-center gap-1.5 min-w-0">
                              <span
                                className="inline-block w-2.5 h-1 rounded-full flex-none"
                                style={{ background: entry.color || 'var(--mf-accent)' }}
                              />
                              <span className="truncate">{String(entry.name ?? '')}</span>
                            </span>
                            <span className="font-semibold flex-none">
                              {entry.value !== null && entry.value !== undefined ? `${entry.value} ms` : '—'}
                            </span>
                          </div>
                        ))}
                      </div>
                    </div>
                  )
                }}
              />
              {visibleSeries.map(item => (
                <Line
                  key={item.target_id}
                  type="monotone"
                  dataKey={item.target_id}
                  name={item.label}
                  stroke={seriesColorMap.get(item.target_id) ?? '#18a3ba'}
                  strokeWidth={2}
                  dot={false}
                  activeDot={{ r: 3.5, strokeWidth: 0 }}
                  connectNulls={false}
                  isAnimationActive={false}
                />
              ))}
            </LineChart>
          </ResponsiveContainer>
        </div>
      )}

      {data.series.length > 0 && (
        <div className="px-1">
          <ZoomRangeSlider value={zoom} minRange={5} onChange={setZoom} />
        </div>
      )}

      {data.series.length > 0 && (
        <div className="flex items-center flex-wrap gap-1.5">
          {data.series.map((item, idx) => {
            const hidden = Boolean(hiddenIds[item.target_id])
            const lossPct = item.summary.failure_rate_pct ?? item.summary.timeout_rate_pct
            const focused = initialFocusTargetId === item.target_id
            const color = resolveSeriesColor(item.color, idx)
            return (
              <button
                key={item.target_id}
                type="button"
                className="mf-btn xs tabular-nums"
                style={{
                  opacity: hidden ? 0.42 : 1,
                  borderColor: focused ? 'var(--mf-accent)' : undefined,
                  background: focused ? 'var(--mf-info-bg)' : undefined,
                  color: focused ? 'var(--mf-info-fg)' : undefined,
                }}
                onClick={() => setHiddenIds(prev => ({ ...prev, [item.target_id]: !prev[item.target_id] }))}
              >
                <span
                  className="inline-block w-2.5 h-[3px] rounded-full flex-none"
                  style={{ background: color }}
                />
                <span>{item.label}</span>
                {lossPct !== null && lossPct !== undefined && lossPct > 0 && (
                  <span style={{ color: 'var(--mf-warn-fg)' }}>· 丢{Math.round(lossPct)}%</span>
                )}
              </button>
            )
          })}
        </div>
      )}
    </div>
  )
}
