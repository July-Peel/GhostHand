import { useEffect, useRef } from 'react'
import type { TcpHistoryPoint } from '../../services/probes'

const PAD_LEFT = 48
const PAD_RIGHT = 16
const PAD_TOP = 10
const PAD_BOTTOM = 24

export function LossChart({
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
    const xAt = (i: number) =>
      points.length === 1 ? PAD_LEFT + plotW / 2 : PAD_LEFT + (i / (points.length - 1)) * plotW
    const barW = Math.max(4, Math.min(18, (plotW / Math.max(1, points.length)) * 0.6))

    points.forEach((p, i) => {
      // No-observation / sleep gaps have connection_n === 0 and timeout_rate_pct === null: leave blank!
      if (p.timeout_rate_pct === null || p.connection_n === 0) return
      const pct = Math.max(0, Math.min(100, p.timeout_rate_pct))
      if (pct <= 0) return
      const x = xAt(i) - barW / 2
      const barH = Math.max(2, (pct / 100) * plotH)
      const y = PAD_TOP + plotH - barH
      ctx.fillStyle = pct >= 50 ? dangerColor : warnColor
      ctx.fillRect(x, y, barW, barH)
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
