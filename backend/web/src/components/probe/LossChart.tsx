import { useEffect, useRef } from 'react'
import type { TcpHistoryPoint } from '../../services/probes'

const PAD_LEFT = 48
const PAD_RIGHT = 16
const PAD_TOP = 10
const PAD_BOTTOM = 24

/** 计算丢包参考图的时间轴起止区间，使柱状图位置与延迟图严格对齐真实时间。 */
function resolveLossTimeRange(points: TcpHistoryPoint[], from?: number, to?: number): [number, number] {
  const start = typeof from === 'number' && Number.isFinite(from)
    ? from
    : (points[0]?.ts ?? 0)
  const end = typeof to === 'number' && Number.isFinite(to)
    ? to
    : (points[points.length - 1]?.ts ?? start + 1)
  return end > start ? [start, end] : [start, start + 1]
}

export function LossChart({
  points,
  from,
  to,
  step = 'raw',
  stepMs,
  activeIndex,
  onHoverIndex,
}: {
  points: TcpHistoryPoint[]
  from?: number
  to?: number
  step?: 'raw' | '1m' | '1h'
  stepMs?: number | null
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
    const height = canvas.clientHeight || 120
    const dpr = window.devicePixelRatio || 1
    canvas.width = Math.round(width * dpr)
    canvas.height = Math.round(height * dpr)
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)

    const style = getComputedStyle(document.documentElement)
    const warnColor = style.getPropertyValue('--warning').trim() || '#d97706'
    const dangerColor = style.getPropertyValue('--danger').trim() || '#be123c'
    const gridColor = style.getPropertyValue('--line').trim() || '#e4e4e7'
    const textColor = style.getPropertyValue('--subtle').trim() || '#71717a'

    ctx.clearRect(0, 0, width, height)
    const plotW = Math.max(10, width - PAD_LEFT - PAD_RIGHT)
    const plotH = Math.max(10, height - PAD_TOP - PAD_BOTTOM)

    ctx.strokeStyle = gridColor
    ctx.fillStyle = textColor
    ctx.font = '11px Inter, system-ui, sans-serif'
    ctx.textAlign = 'right'
    ctx.textBaseline = 'middle'
    for (const pct of [0, 50, 100]) {
      const y = PAD_TOP + plotH * (1 - pct / 100)
      ctx.beginPath()
      ctx.moveTo(PAD_LEFT, y)
      ctx.lineTo(PAD_LEFT + plotW, y)
      ctx.stroke()
      ctx.fillText(`${pct}%`, PAD_LEFT - 6, y)
    }

    if (points.length === 0) return
    const [minTs, maxTs] = resolveLossTimeRange(points, from, to)
    const spanMs = Math.max(1, maxTs - minTs)
    const xAtTs = (ts: number) => {
      const clamped = Math.max(0, Math.min(1, (ts - minTs) / spanMs))
      return PAD_LEFT + clamped * plotW
    }
    const bucketMs = stepMs ?? (step === '1h' ? 3_600_000 : step === '1m' ? 60_000 : 15_000)
    const approxSlots = Math.max(1, Math.round(spanMs / bucketMs))
    const barW = Math.max(3, Math.min(16, (plotW / Math.max(approxSlots, points.length)) * 0.65))

    points.forEach(p => {
      // No-observation / sleep gaps have connection_n === 0 and timeout_rate_pct === null: leave blank!
      if (p.timeout_rate_pct === null || p.connection_n === 0) return
      const pct = Math.max(0, Math.min(100, p.timeout_rate_pct))
      if (pct <= 0) return
      const x = xAtTs(p.ts) - barW / 2
      const barH = Math.max(2, (pct / 100) * plotH)
      const y = PAD_TOP + plotH - barH
      ctx.fillStyle = pct >= 50 ? dangerColor : warnColor
      ctx.fillRect(x, y, barW, barH)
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
  }, [points, from, to, step, stepMs, activeIndex])

  function handlePointer(clientX: number, rect: DOMRect) {
    if (points.length === 0) return
    const rel = clientX - rect.left - PAD_LEFT
    const plotW = Math.max(10, rect.width - PAD_LEFT - PAD_RIGHT)
    const [minTs, maxTs] = resolveLossTimeRange(points, from, to)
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
        <span>TCP 超时率（丢包参考，%）</span>
        <span className="chart-legend">无观测/休眠区间留白</span>
      </div>
      <canvas
        ref={canvasRef}
        className="probe-canvas"
        height={120}
        onPointerMove={e => handlePointer(e.clientX, e.currentTarget.getBoundingClientRect())}
        onPointerLeave={() => onHoverIndex(null)}
      />
    </div>
  )
}
