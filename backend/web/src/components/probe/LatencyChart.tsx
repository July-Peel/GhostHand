import { useEffect, useRef } from 'react'
import type { TcpHistoryPoint } from '../../services/probes'

const PAD_LEFT = 48
const PAD_RIGHT = 16
const PAD_TOP = 14
const PAD_BOTTOM = 24

export function LatencyChart({
  points,
  activeIndex,
  onHoverIndex,
}: {
  points: TcpHistoryPoint[]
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
    const xAt = (i: number) =>
      points.length === 1 ? PAD_LEFT + plotW / 2 : PAD_LEFT + (i / (points.length - 1)) * plotW
    const yAt = (ms: number) => PAD_TOP + plotH * (1 - Math.min(1, ms / maxMs))

    // Draw connected line segments; break immediately on failures or no-observation gaps.
    ctx.strokeStyle = lineColor
    ctx.lineWidth = 2
    ctx.beginPath()
    let drawing = false
    points.forEach((p, i) => {
      if (p.avg_latency_us === null) {
        drawing = false
        return
      }
      const x = xAt(i)
      const y = yAt(p.avg_latency_us / 1000)
      if (!drawing) {
        ctx.moveTo(x, y)
        drawing = true
      } else {
        ctx.lineTo(x, y)
      }
    })
    ctx.stroke()

    // Draw points & explicit failure markers (excluding blank sleep/no-observation gaps).
    points.forEach((p, i) => {
      const x = xAt(i)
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
      const x = xAt(activeIndex)
      ctx.strokeStyle = textColor
      ctx.lineWidth = 1
      ctx.setLineDash([3, 3])
      ctx.beginPath()
      ctx.moveTo(x, PAD_TOP)
      ctx.lineTo(x, PAD_TOP + plotH)
      ctx.stroke()
      ctx.setLineDash([])
    }
  }, [points, activeIndex])

  function handlePointer(clientX: number, rect: DOMRect) {
    if (points.length === 0) return
    const rel = clientX - rect.left - PAD_LEFT
    const plotW = Math.max(10, rect.width - PAD_LEFT - PAD_RIGHT)
    const idx = Math.round((rel / plotW) * (points.length - 1))
    onHoverIndex(Math.max(0, Math.min(points.length - 1, idx)))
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
