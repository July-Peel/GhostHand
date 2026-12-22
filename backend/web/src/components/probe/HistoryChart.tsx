import { useState } from 'react'
import type { ProbeWindowKey, TcpTargetHistory } from '../../services/probes'
import { formatLatencyMs, formatRatePct } from '../../services/probes'
import { LatencyChart } from './LatencyChart'
import { LossChart } from './LossChart'

const WINDOWS: { key: ProbeWindowKey; label: string }[] = [
  { key: '5m', label: '近 5 分钟' },
  { key: '1h', label: '1 小时' },
  { key: '24h', label: '24 小时' },
  { key: '7d', label: '7 天' },
  { key: '30d', label: '30 天' },
]

const fullTime = new Intl.DateTimeFormat('zh-CN', {
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
})

export function HistoryChart({
  history,
  windowKey,
  onChangeWindow,
}: {
  history: TcpTargetHistory
  windowKey: ProbeWindowKey
  onChangeWindow: (key: ProbeWindowKey) => void
}) {
  const [hoverIdx, setHoverIdx] = useState<number | null>(null)
  const stepMs = history.step_ms ?? (history.step === '1h' ? 3_600_000 : history.step === '1m' ? 60_000 : null)
  const inspected = hoverIdx !== null ? history.points[hoverIdx] : null

  return (
    <section
      className="probe-history-section"
      tabIndex={0}
      aria-label="TCPing 延迟与超时率历史图表（可用左右方向键检查时间桶）"
      onKeyDown={e => {
        if (history.points.length === 0) return
        if (e.key === 'ArrowRight') {
          e.preventDefault()
          setHoverIdx(prev => prev === null ? 0 : Math.min(history.points.length - 1, prev + 1))
        } else if (e.key === 'ArrowLeft') {
          e.preventDefault()
          setHoverIdx(prev => prev === null ? history.points.length - 1 : Math.max(0, prev - 1))
        } else if (e.key === 'Escape') {
          setHoverIdx(null)
        }
      }}
    >
      <div className="probe-window-bar">
        <div className="window-pills" role="tablist" aria-label="时间范围">
          {WINDOWS.map(w => (
            <button
              key={w.key}
              type="button"
              role="tab"
              aria-selected={windowKey === w.key}
              className={'window-pill' + (windowKey === w.key ? ' is-active' : '')}
              onClick={() => { setHoverIdx(null); onChangeWindow(w.key) }}
            >
              {w.label}
            </button>
          ))}
        </div>
        <span className="probe-step-badge">粒度：{stepMs ? (stepMs % 3_600_000 === 0 ? stepMs / 3_600_000 + 'h' : stepMs / 60_000 + 'm') : '原始采样'}</span>
      </div>

      <LatencyChart
        points={history.points}
        from={history.from}
        to={history.to}
        step={history.step}
        stepMs={stepMs}
        activeIndex={hoverIdx}
        onHoverIndex={setHoverIdx}
      />
      <LossChart
        points={history.points}
        from={history.from}
        to={history.to}
        step={history.step}
        stepMs={stepMs}
        activeIndex={hoverIdx}
        onHoverIndex={setHoverIdx}
      />

      <div className="probe-bucket-inspector" role="status" aria-live="polite">
        {inspected ? (
          inspected.connection_n === 0 && inspected.dns_error_n === 0 && inspected.local_error_n === 0 ? (
            <span>{fullTime.format(inspected.ts)} · 无观测记录（休眠、暂停或离线）</span>
          ) : (
            <span>
              <strong>{fullTime.format(inspected.ts)}</strong>
              {' · '}成功 {inspected.ok_n} / N={inspected.connection_n}
              {' · '}均值 {formatLatencyMs(inspected.avg_latency_us)}
              {' · '}超时 {inspected.timeout_n}（{formatRatePct(inspected.timeout_rate_pct)}）
              {' · '}拒绝 {inspected.refused_n}
              {' · '}其他连接错 {inspected.connect_error_n}
              {' · '}DNS 错 {inspected.dns_error_n}
              {' · '}本地错 {inspected.local_error_n}
            </span>
          )
        ) : (
          <span>悬停图表或使用键盘左右方向键查看单个时间桶明细。</span>
        )}
      </div>

      <p className="probe-methodology-note">
        注：仅统计 TCP 建连超时，无法直接测量真实丢包率；连接被拒说明收到对端响应，归入连接失败率而不计入超时率。
      </p>
    </section>
  )
}
