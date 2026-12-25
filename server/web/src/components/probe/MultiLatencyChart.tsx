import { useEffect, useMemo, useRef, useState } from 'react'
import type { PointerEvent as ReactPointerEvent } from 'react'
import type { DeviceTcpSeries, DeviceTcpSeriesItem, ProbeWindowKey, TcpHistoryPoint } from '../../services/probes'

const PAD_LEFT = 54
const PAD_RIGHT = 18
const PAD_TOP = 18
const PAD_BOTTOM = 28

const RANGE_OPTIONS: { key: ProbeWindowKey; label: string }[] = [
  { key: '1h', label: '1 小时' },
  { key: '6h', label: '6 小时' },
  { key: '24h', label: '1 天' },
  { key: '7d', label: '7 天' },
  { key: '30d', label: '30 天' },
]

const hmFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
const mdHmFmt = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false })

function formatAxisTime(ts: number, spanMs: number): string {
  return spanMs > 36 * 3_600_000 ? mdHmFmt.format(ts) : hmFmt.format(ts)
}

function formatTooltipTime(ts: number, spanMs: number): string {
  return spanMs > 36 * 3_600_000 ? mdHmFmt.format(ts) : hmFmt.format(ts)
}

/** 削峰平滑：3 点中值去尖刺 + 轻量 EMA，平滑主曲线同时保留原始曲线叠绘对比（对齐 monitor-probe）。 */
function smoothSeriesMs(points: TcpHistoryPoint[]): (number | null)[] {
  const raw = points.map(p => (p.avg_latency_us !== null ? p.avg_latency_us / 1000 : null))
  if (raw.length < 3) return raw

  // 1. 3-point median despike (ignoring nulls so outage gaps stay broken)
  const despiked: (number | null)[] = raw.map((val, idx) => {
    if (val === null) return null
    const prev = idx > 0 ? raw[idx - 1] : null
    const next = idx + 1 < raw.length ? raw[idx + 1] : null
    if (prev !== null && next !== null) {
      const sorted = [prev, val, next].sort((a, b) => a - b)
      return sorted[1]
    }
    return val
  })

  // 2. Exponential moving average per contiguous segment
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

function findNearestPoint(points: TcpHistoryPoint[], targetTs: number, maxDeltaMs: number): TcpHistoryPoint | null {
  if (points.length === 0) return null
  let lo = 0
  let hi = points.length - 1
  while (lo < hi) {
    const mid = (lo + hi) >> 1
    if (points[mid].ts < targetTs) lo = mid + 1
    else hi = mid
  }
  let best = points[lo]
  let bestDist = Math.abs(best.ts - targetTs)
  if (lo > 0) {
    const prev = points[lo - 1]
    const d = Math.abs(prev.ts - targetTs)
    if (d < bestDist) {
      best = prev
      bestDist = d
    }
  }
  return bestDist <= maxDeltaMs ? best : null
}

function computeNiceMax(rawMax: number): number {
  if (rawMax <= 10) return 10
  const padded = rawMax * 1.15
  const mag = Math.pow(10, Math.floor(Math.log10(padded)))
  const norm = padded / mag
  const step = norm <= 1.5 ? 1.5 : norm <= 2 ? 2 : norm <= 4 ? 4 : norm <= 5 ? 5 : norm <= 8 ? 8 : 10
  return Math.ceil(step * mag)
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
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const containerRef = useRef<HTMLDivElement>(null)
  const [despike, setDespike] = useState(true)
  const [hiddenIds, setHiddenIds] = useState<Record<string, boolean>>({})
  const [zoom, setZoom] = useState<[number, number]>([0, 1])
  const [hoverTs, setHoverTs] = useState<number | null>(null)
  const [hoverX, setHoverX] = useState<number>(0)
  const dragRef = useRef<{ mode: 'left' | 'right' | 'move'; startX: number; startZoom: [number, number] } | null>(null)

  // Reset zoom when window or device changes.
  useEffect(() => {
    setZoom([0, 1])
    setHoverTs(null)
  }, [data.device_id, windowKey])

  const visibleSeries = useMemo(
    () => data.series.filter(s => !hiddenIds[s.target_id]),
    [data.series, hiddenIds],
  )

  const [viewFrom, viewTo] = useMemo(() => {
    const fullSpan = Math.max(1, data.to - data.from)
    const from = Math.round(data.from + zoom[0] * fullSpan)
    const to = Math.round(data.from + zoom[1] * fullSpan)
    return [from, Math.max(from + 1, to)]
  }, [data.from, data.to, zoom])

  const smoothedMap = useMemo(() => {
    const map = new Map<string, (number | null)[]>()
    for (const s of data.series) {
      map.set(s.target_id, smoothSeriesMs(s.points))
    }
    return map
  }, [data.series])

  // Collect tooltip entries near hoverTs across all visible series.
  const hoverSnapshot = useMemo(() => {
    if (hoverTs === null) return null
    const viewSpan = Math.max(1, viewTo - viewFrom)
    const tolerance = Math.max(30_000, viewSpan * 0.03)
    const rows: { item: DeviceTcpSeriesItem; ms: number | null; failed: boolean; ts: number }[] = []
    let snapTs = hoverTs
    for (const item of visibleSeries) {
      const pt = findNearestPoint(item.points, hoverTs, tolerance)
      if (!pt) continue
      snapTs = pt.ts
      const ms = pt.avg_latency_us !== null ? pt.avg_latency_us / 1000 : null
      const failed = ms === null && (pt.timeout_n + pt.refused_n + pt.connect_error_n + pt.dns_error_n + pt.local_error_n > 0)
      rows.push({ item, ms, failed, ts: pt.ts })
    }
    return rows.length > 0 ? { ts: snapTs, rows } : null
  }, [hoverTs, visibleSeries, viewFrom, viewTo])

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas) return
    const ctx = canvas.getContext('2d')
    if (!ctx) return

    const width = canvas.clientWidth || 720
    const height = canvas.clientHeight || 300
    const dpr = window.devicePixelRatio || 1
    canvas.width = Math.round(width * dpr)
    canvas.height = Math.round(height * dpr)
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)

    const style = getComputedStyle(document.documentElement)
    const gridColor = style.getPropertyValue('--line').trim() || 'rgba(148,163,184,0.22)'
    const textColor = style.getPropertyValue('--subtle').trim() || '#94a3b8'

    ctx.clearRect(0, 0, width, height)
    const plotW = Math.max(20, width - PAD_LEFT - PAD_RIGHT)
    const plotH = Math.max(20, height - PAD_TOP - PAD_BOTTOM)
    const viewSpan = Math.max(1, viewTo - viewFrom)

    // Determine Y max over visible range.
    const visibleValues: number[] = []
    for (const s of visibleSeries) {
      const smoothed = smoothedMap.get(s.target_id)
      for (let i = 0; i < s.points.length; i++) {
        const p = s.points[i]
        if (p.ts < viewFrom || p.ts > viewTo) continue
        const v = despike ? smoothed?.[i] ?? null : (p.avg_latency_us !== null ? p.avg_latency_us / 1000 : null)
        if (v !== null && Number.isFinite(v)) visibleValues.push(v)
      }
    }
    const maxMs = visibleValues.length > 0 ? computeNiceMax(Math.max(...visibleValues)) : 80

    const xAt = (ts: number) => PAD_LEFT + ((ts - viewFrom) / viewSpan) * plotW
    const yAt = (ms: number) => PAD_TOP + plotH * (1 - Math.min(1, Math.max(0, ms / maxMs)))

    // Horizontal dashed grid + Y labels (0 ms .. maxMs)
    ctx.font = '11px Inter, system-ui, sans-serif'
    ctx.textAlign = 'right'
    ctx.textBaseline = 'middle'
    ctx.fillStyle = textColor
    ctx.strokeStyle = gridColor
    ctx.lineWidth = 1
    for (let i = 0; i <= 4; i++) {
      const ratio = i / 4
      const y = PAD_TOP + plotH * (1 - ratio)
      ctx.save()
      ctx.setLineDash([3, 4])
      ctx.beginPath()
      ctx.moveTo(PAD_LEFT, y)
      ctx.lineTo(PAD_LEFT + plotW, y)
      ctx.stroke()
      ctx.restore()
      ctx.fillText(`${Math.round(maxMs * ratio)} ms`, PAD_LEFT - 8, y)
    }

    // X-axis ticks (5 evenly spaced labels)
    ctx.textAlign = 'center'
    ctx.textBaseline = 'top'
    for (let i = 0; i <= 4; i++) {
      const ts = viewFrom + (viewSpan * i) / 4
      const x = PAD_LEFT + (plotW * i) / 4
      ctx.fillText(formatAxisTime(ts, viewSpan), x, PAD_TOP + plotH + 8)
    }

    // Clip to plot box for series lines.
    ctx.save()
    ctx.beginPath()
    ctx.rect(PAD_LEFT, PAD_TOP - 2, plotW, plotH + 4)
    ctx.clip()

    for (const s of visibleSeries) {
      const pts = s.points
      if (pts.length === 0) continue
      const bucketMs = s.step_ms ?? (s.step === '1h' ? 3_600_000 : s.step === '1m' ? 60_000 : null)
      const smoothed = smoothedMap.get(s.target_id) ?? []

      const drawPolyline = (values: (number | null)[], lineWidth: number, alpha: number) => {
        ctx.save()
        ctx.globalAlpha = alpha
        ctx.strokeStyle = s.color
        ctx.lineWidth = lineWidth
        ctx.lineJoin = 'round'
        ctx.lineCap = 'round'
        ctx.beginPath()
        let drawing = false
        let prevPt: TcpHistoryPoint | null = null
        for (let i = 0; i < pts.length; i++) {
          const p = pts[i]
          const v = values[i]
          if (v === null || !Number.isFinite(v)) {
            drawing = false
            prevPt = null
            continue
          }
          const maxGap = bucketMs
            ? bucketMs * 2.5
            : Math.max(prevPt?.effective_interval_ms ?? 0, p.effective_interval_ms ?? 0, 15_000) * 3
          if (prevPt && p.ts - prevPt.ts > maxGap) {
            drawing = false
          }
          const x = xAt(p.ts)
          const y = yAt(v)
          if (!drawing) {
            ctx.moveTo(x, y)
            drawing = true
          } else {
            ctx.lineTo(x, y)
          }
          prevPt = p
        }
        ctx.stroke()
        ctx.restore()
      }

      const rawVals = pts.map(p => (p.avg_latency_us !== null ? p.avg_latency_us / 1000 : null))
      if (despike) {
        // Faint raw spikes underneath + bold smoothed curve on top (matching reference screenshot 2).
        drawPolyline(rawVals, 1, 0.28)
        drawPolyline(smoothed, 2.1, 0.96)
      } else {
        drawPolyline(rawVals, 1.9, 0.95)
      }
    }

    // Hover crosshair & dots
    if (hoverSnapshot) {
      const cx = xAt(hoverSnapshot.ts)
      ctx.save()
      ctx.strokeStyle = textColor
      ctx.globalAlpha = 0.65
      ctx.lineWidth = 1
      ctx.setLineDash([3, 3])
      ctx.beginPath()
      ctx.moveTo(cx, PAD_TOP)
      ctx.lineTo(cx, PAD_TOP + plotH)
      ctx.stroke()
      ctx.restore()

      for (const row of hoverSnapshot.rows) {
        if (row.ms === null) continue
        const x = xAt(row.ts)
        const y = yAt(row.ms)
        ctx.fillStyle = row.item.color
        ctx.beginPath()
        ctx.arc(x, y, 3.8, 0, Math.PI * 2)
        ctx.fill()
      }
    }

    ctx.restore()
  }, [visibleSeries, smoothedMap, viewFrom, viewTo, despike, hoverSnapshot])

  function handleCanvasPointer(e: ReactPointerEvent<HTMLCanvasElement>) {
    const rect = e.currentTarget.getBoundingClientRect()
    const relX = e.clientX - rect.left
    const plotW = Math.max(20, rect.width - PAD_LEFT - PAD_RIGHT)
    const ratio = Math.max(0, Math.min(1, (relX - PAD_LEFT) / plotW))
    setHoverX(relX)
    setHoverTs(Math.round(viewFrom + ratio * Math.max(1, viewTo - viewFrom)))
  }

  function startSliderDrag(mode: 'left' | 'right' | 'move', e: ReactPointerEvent<HTMLDivElement>) {
    e.stopPropagation()
    e.currentTarget.setPointerCapture(e.pointerId)
    dragRef.current = { mode, startX: e.clientX, startZoom: [...zoom] as [number, number] }
  }

  function moveSliderDrag(e: ReactPointerEvent<HTMLDivElement>) {
    const drag = dragRef.current
    const track = e.currentTarget.parentElement
    if (!drag || !track) return
    const width = Math.max(40, track.clientWidth)
    const dx = (e.clientX - drag.startX) / width
    const [s0, s1] = drag.startZoom
    const minSpan = 0.05
    if (drag.mode === 'left') {
      setZoom([Math.max(0, Math.min(s1 - minSpan, s0 + dx)), s1])
    } else if (drag.mode === 'right') {
      setZoom([s0, Math.min(1, Math.max(s0 + minSpan, s1 + dx))])
    } else {
      const span = s1 - s0
      const next0 = Math.max(0, Math.min(1 - span, s0 + dx))
      setZoom([next0, next0 + span])
    }
  }

  function endSliderDrag() {
    dragRef.current = null
  }

  function toggleSeries(targetId: string) {
    setHiddenIds(prev => ({ ...prev, [targetId]: !prev[targetId] }))
  }

  const tooltipLeft = containerRef.current
    ? Math.min(Math.max(PAD_LEFT + 12, hoverX + 14), Math.max(PAD_LEFT + 12, containerRef.current.clientWidth - 210))
    : PAD_LEFT + 12

  return (
    <section className="multi-latency-section" aria-label="多目标网络延迟趋势图">
      <div className="multi-latency-toolbar">
        <div className="multi-latency-ranges" role="tablist" aria-label="延迟时间范围">
          {RANGE_OPTIONS.map(opt => (
            <button
              key={opt.key}
              type="button"
              role="tab"
              aria-selected={windowKey === opt.key}
              className={'latency-range-pill' + (windowKey === opt.key ? ' is-active' : '')}
              onClick={() => onChangeWindow(opt.key)}
            >
              {opt.label}
            </button>
          ))}
        </div>

        <label className="despike-toggle">
          <input
            type="checkbox"
            checked={despike}
            onChange={e => setDespike(e.target.checked)}
          />
          <span className="despike-switch" aria-hidden="true" />
          <span>削峰</span>
        </label>
      </div>

      <div ref={containerRef} className="multi-latency-canvas-wrap">
        <canvas
          ref={canvasRef}
          className="multi-latency-canvas"
          height={300}
          onPointerMove={handleCanvasPointer}
          onPointerLeave={() => setHoverTs(null)}
        />

        {hoverSnapshot && (
          <div className="multi-latency-tooltip" style={{ left: `${tooltipLeft}px` }}>
            <div className="multi-latency-tooltip-time">
              {formatTooltipTime(hoverSnapshot.ts, Math.max(1, viewTo - viewFrom))}
            </div>
            {hoverSnapshot.rows.map(row => (
              <div key={row.item.target_id} className="multi-latency-tooltip-row">
                <span className="multi-latency-tooltip-name" style={{ color: row.item.color }}>
                  {row.item.label}
                </span>
                <strong>
                  {row.ms !== null ? `${Math.round(row.ms)} ms` : row.failed ? '超时/失败' : '—'}
                </strong>
              </div>
            ))}
          </div>
        )}

        {data.series.length === 0 && (
          <div className="multi-latency-empty">暂无已启用的 TCPing 监测目标，请在上方勾选全局目标或添加自定义目标。</div>
        )}
      </div>

      {/* Interactive Zoom / Pan Slider matching reference screenshot 2 */}
      {data.series.length > 0 && (
        <div className="multi-latency-zoom-bar" aria-label="时间范围缩放条">
          <div
            className="multi-latency-zoom-window"
            style={{ left: `${zoom[0] * 100}%`, width: `${(zoom[1] - zoom[0]) * 100}%` }}
            onPointerDown={e => startSliderDrag('move', e)}
            onPointerMove={moveSliderDrag}
            onPointerUp={endSliderDrag}
            onPointerCancel={endSliderDrag}
          >
            <div
              className="multi-latency-zoom-handle is-left"
              onPointerDown={e => startSliderDrag('left', e)}
              onPointerMove={moveSliderDrag}
              onPointerUp={endSliderDrag}
              onPointerCancel={endSliderDrag}
            />
            <div
              className="multi-latency-zoom-handle is-right"
              onPointerDown={e => startSliderDrag('right', e)}
              onPointerMove={moveSliderDrag}
              onPointerUp={endSliderDrag}
              onPointerCancel={endSliderDrag}
            />
          </div>
        </div>
      )}

      {/* Legend Pills with Loss % matching reference screenshot 2 */}
      {data.series.length > 0 && (
        <div className="multi-latency-legends">
          {data.series.map(item => {
            const hidden = Boolean(hiddenIds[item.target_id])
            const lossPct = item.summary.failure_rate_pct ?? item.summary.timeout_rate_pct
            const focused = initialFocusTargetId === item.target_id
            return (
              <button
                key={item.target_id}
                type="button"
                className={
                  'multi-latency-legend-pill'
                  + (hidden ? ' is-hidden' : '')
                  + (focused ? ' is-focused' : '')
                }
                onClick={() => toggleSeries(item.target_id)}
                title={`${item.endpoint} · 点击切换显示`}
              >
                <span className="legend-dash" style={{ backgroundColor: item.color }} />
                <span>{item.label}</span>
                {lossPct !== null && lossPct !== undefined && lossPct > 0 && (
                  <span className="legend-loss">丢 {Math.round(lossPct)}%</span>
                )}
              </button>
            )
          })}
        </div>
      )}
    </section>
  )
}
