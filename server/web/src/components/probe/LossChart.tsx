import { useMemo } from 'react'
import { Bar, BarChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from 'recharts'
import type { TcpHistoryPoint } from '../../services/probes'
import { useMaofanTheme } from '../../theme'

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
  const { resolvedDark } = useMaofanTheme()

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

  const gridStroke = resolvedDark ? 'rgba(152, 162, 179, 0.14)' : 'rgba(110, 119, 129, 0.16)'
  const tickFill = resolvedDark ? '#98a2b3' : '#6e7781'
  const cursorFill = resolvedDark ? 'rgba(255, 255, 255, 0.05)' : 'rgba(15, 23, 42, 0.04)'

  return (
    <div className="flex flex-col gap-2">
      <div className="text-[12px] font-semibold" style={{ color: 'var(--mf-muted)' }}>
        TCP 超时率 (%)
      </div>
      <div className="w-full h-[136px]">
        <ResponsiveContainer width="100%" height="100%">
          <BarChart data={data} margin={{ top: 6, right: 8, left: -12, bottom: 0 }}>
            <CartesianGrid vertical={false} stroke={gridStroke} strokeDasharray="3 3" />
            <XAxis
              dataKey="time"
              tick={{ fontSize: 11, fill: tickFill }}
              tickLine={false}
              axisLine={false}
              minTickGap={24}
            />
            <YAxis
              domain={[0, 100]}
              tick={{ fontSize: 11, fill: tickFill }}
              tickLine={false}
              axisLine={false}
              unit="%"
              width={48}
            />
            <Tooltip
              cursor={{ fill: cursorFill }}
              animationDuration={120}
              content={({ active, payload, label }) => {
                if (!active || !payload || payload.length === 0) return null
                const entry = payload[0]
                const val = entry?.value
                return (
                  <div
                    className="rounded-[10px] border px-3 py-2 text-[12px] tabular-nums"
                    style={{
                      background: 'var(--mf-card)',
                      borderColor: 'var(--mf-border)',
                      boxShadow: 'var(--mf-shadow-lg)',
                      color: 'var(--mf-ink)',
                    }}
                  >
                    <div className="font-medium mb-1" style={{ color: 'var(--mf-muted)' }}>
                      {String(label ?? '')}
                    </div>
                    <div className="flex items-center justify-between gap-3">
                      <span className="inline-flex items-center gap-1.5">
                        <span
                          className="inline-block w-2 h-2 rounded-full"
                          style={{ background: 'var(--mf-down)' }}
                        />
                        超时率
                      </span>
                      <span className="font-semibold">
                        {val !== null && val !== undefined ? `${val}%` : '—'}
                      </span>
                    </div>
                  </div>
                )
              }}
            />
            <Bar
              dataKey="loss"
              name="超时率"
              fill="var(--mf-down)"
              radius={[3, 3, 0, 0]}
              maxBarSize={18}
              isAnimationActive={false}
            />
          </BarChart>
        </ResponsiveContainer>
      </div>
    </div>
  )
}
