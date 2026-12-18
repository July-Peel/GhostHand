import { useEffect, useRef } from 'react'
import type { TcpHistoryPoint } from '../../services/probes'

const PAD_LEFT = 48
const PAD_RIGHT = 16
const PAD_TOP = 14
const PAD_BOTTOM = 24

/** 根据采样粒度计算判定“时间断档”的最大允许间隔毫秒数（超过该阈值即断开折线，不跨离线区间连线）。 */
function resolveMaxGapMs(points: TcpHistoryPoint[], step: 'raw' | '1m' | '1h'): number {
  if (step === '1h') return Math.round(2.5 * 3_600_000)
  if (step === '1m') return Math.round(2.5 * 60_000)
  const declared = points
    .map(p => p.effective_interval_ms)
    .filter((v): v is number => typeof v === 'number' && Number.isFinite(v) && v > 0)
  const baseMs = declared.length > 0 ? Math.max(...declared) : 15_000
  return Math.max(45_000, Math.round(baseMs * 2.5))
}

/** 计算当前时间轴的起止毫秒区间，用于按真实时间戳映射横坐标。 */
function resolveTimeRange(points: TcpHistoryPoint[], from?: number, to?: number): [number, number] {
  const start = typeof from === 'number' && Number.isFinite(from)
    ? from
    : (points[0]?.ts ?? 0)
  const end = typeof to === 'number' && Number.isFinite(to)
    ? to
    : (points[points.length - 1]?.ts ?? start + 1)
  return end > start ? [start, end] : [start, start + 1]
}

export function LatencyChart({
  points,
  from,
  to,
  step = 'raw',
  activeIndex,
  onHoverIndex,
}: {
  points: TcpHistoryPoint[]
  from?: number
  to?: number
  step?: 'raw' | '1m' | '1h'
  activeIndex: number | null
  onHoverIndex: (index: number | null) => void
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null)

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas) return
    const ctx = canvas.getContext('2d')
    if (!ctx) return

    const width = canvas.clientWidth || 640
    const height = canvas.clientHeight || 190
    const dpr = window.devicePixelRatio || 1
    canvas.width = Math.round(width * dpr)
    canvas.height = Math.round(height * dpr)
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)

    const style = getComputedStyle(document.documentElement)
    const lineColor = style.getPropertyValue('--primary').trim() || '#4f46e5'
    const dangerColor = style.getPropertyValue('--danger').trim() || '#be123c'
    const gridColor = style.getPropertyValue('--line').trim() || '#e4e4e7'
    const textColor = style.getPropertyValue('--subtle').trim() || '#71717a'

    ctx.clearRect(0, 0, width, height)
    const plotW = Math.max(10, width - PAD_LEFT - PAD_RIGHT)
    const plotH = Math.max(10, height - PAD_TOP - PAD_BOTTOM)

    const latenciesMs = points
      .map(p => (p.avg_latency_us !== null ? p.avg_latency_us / 1000 : null))
      .filter((v): v is number => v !== null && Number.isFinite(v))
    const maxMs = latenciesMs.length > 0 ? Math.max(10, Math.ceil(Math.max(...latenciesMs) * 1.15)) : 100

    // Horizontal gridlines & Y-axis labels (ms)
    ctx.strokeStyle = gridColor
    ctx.fillStyle = textColor
    ctx.font = '11px Inter, system-ui, sans-serif'
    ctx.textAlign = 'right'
    ctx.textBaseline = 'middle'
    for (let i = 0; i <= 4; i++) {
      const ratio = i / 4
      const y = PAD_TOP + plotH * (1 - ratio)
      ctx.beginPath()
      ctx.moveTo(PAD_LEFT, y)
      ctx.lineTo(PAD_LEFT + plotW, y)
      ctx.stroke()
      ctx.fillText(`${Math.round(maxMs * ratio)} ms`, PAD_LEFT - 6, y)
    }

    if (points.length === 0) return
    const [minTs, maxTs] = resolveTimeRange(points, from, to)
    const spanMs = Math.max(1, maxTs - minTs)
    const maxGapMs = resolveMaxGapMs(points, step)
    const xAtTs = (ts: number) => {
      const clamped = Math.max(0, Math.min(1, (ts - minTs) / spanMs))
      return PAD_LEFT + clamped * plotW
    }
    const yAt = (ms: number) => PAD_TOP + plotH * (1 - Math.min(1, ms / maxMs))

    // 按真实时间戳绘制折线；遇到失败点或离线断档（相邻点时间差 > maxGapMs）立即断笔留白（W1 修复）。
    ctx.strokeStyle = lineColor
    ctx.lineWidth = 2
    ctx.beginPath()
    let drawing = false
    let prevOkTs: number | null = null
    points.forEach(p => {
      if (p.avg_latency_us === null) {
        drawing = false
        prevOkTs = null
        return
      }
      if (prevOkTs !== null && p.ts - prevOkTs > maxGapMs) {
        drawing = false
      }
      const x = xAtTs(p.ts)
      const y = yAt(p.avg_latency_us / 1000)
      if (!drawing) {
        ctx.moveTo(x, y)
        drawing = true
      } else {
        ctx.lineTo(x, y)
      }
      prevOkTs = p.ts
    })
    ctx.stroke()

    // Draw points & explicit failure markers (excluding blank sleep/no-observation gaps).
    points.forEach((p, i) => {
      const x = xAtTs(p.ts)
      const hasAnyError = p.timeout_n + p.refused_n + p.connect_error_n + p.dns_error_n + p.local_error_n > 0
      if (p.avg_latency_us !== null) {
        const y = yAt(p.avg_latency_us / 1000)
        ctx.fillStyle = lineColor
        ctx.beginPath()
        ctx.arc(x, y, activeIndex === i ? 4.5 : 2.6, 0, Math.PI * 2)
        ctx.fill()
      } else if (hasAnyError) {
        // Mark failure at baseline with danger diamond without fabricating a 0ms line segment.
        const y = PAD_TOP + plotH - 6
        ctx.fillStyle = dangerColor
        ctx.beginPath()
        ctx.moveTo(x, y - 4)
        ctx.lineTo(x + 4, y)
        ctx.lineTo(x, y + 4)
        ctx.lineTo(x - 4, y)
        ctx.closePath()
        ctx.fill()
      }
    })

    if (activeIndex !== null && activeIndex >= 0 && activeIndex < points.length) {
      const x = xAtTs(points[activeIndex].ts)
      ctx.strokeStyle = textColor
      ctx.lineWidth = 1
      ctx.setLineDash([3, 3])
      ctx.beginPath()
      ctx.moveTo(x, PAD_TOP)
      ctx.lineTo(x, PAD_TOP + plotH)
      ctx.stroke()
      ctx.setLineDash([])
    }
  }, [points, from, to, step, activeIndex])

  function handlePointer(clientX: number, rect: DOMRect) {
    if (points.length === 0) return
    const rel = clientX - rect.left - PAD_LEFT
    const plotW = Math.max(10, rect.width - PAD_LEFT - PAD_RIGHT)
    const [minTs, maxTs] = resolveTimeRange(points, from, to)
    const targetTs = minTs + Math.max(0, Math.min(1, rel / plotW)) * (maxTs - minTs)
    let bestIdx = 0
    let bestDist = Infinity
    for (let i = 0; i < points.length; i++) {
      const dist = Math.abs(points[i].ts - targetTs)
      if (dist < bestDist) {
        bestDist = dist
        bestIdx = i
      }
    }
    onHoverIndex(bestIdx)
  }

  return (
    <div className="probe-chart-box">
      <div className="probe-chart-caption">
        <span>TCP 建连延迟（ms）</span>
        <span className="chart-legend">
          <i className="legend-dot is-primary" /> 成功延迟
          <i className="legend-dot is-danger" /> 失败点（断开折线）
        </span>
      </div>
      <canvas
        ref={canvasRef}
        className="probe-canvas"
        height={190}
        onPointerMove={e => handlePointer(e.clientX, e.currentTarget.getBoundingClientRect())}
        onPointerLeave={() => onHoverIndex(null)}
      />
    </div>
  )
}
