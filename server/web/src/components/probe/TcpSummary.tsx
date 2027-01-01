import type { TcpWindowStats } from '../../services/probes'
import { formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'

const timeFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })

function KpiCard({ label, value, sub, tone }: { label: string; value: string; sub: string; tone?: 'danger' | 'warn' }) {
  const borderColor = tone === 'danger'
    ? 'var(--mf-danger)'
    : tone === 'warn'
      ? 'var(--mf-warn)'
      : 'var(--mf-border)'
  const valueColor = tone === 'danger'
    ? 'var(--mf-danger-fg)'
    : tone === 'warn'
      ? 'var(--mf-warn-fg)'
      : 'var(--mf-ink)'

  return (
    <div
      className="mf-card-subtle flex flex-col gap-0.5"
      style={{ borderColor, padding: '10px 13px' }}
    >
      <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{label}</div>
      <div className="text-[16px] font-bold tabular-nums leading-snug" style={{ color: valueColor }}>
        {value}
      </div>
      <div className="text-[11px] truncate tabular-nums" style={{ color: 'var(--mf-muted)' }}>
        {sub}
      </div>
    </div>
  )
}

export function TcpSummary({
  stats,
  fullRawWindow,
  stale,
}: {
  stats: TcpWindowStats
  fullRawWindow: boolean
  stale?: boolean
}) {
  const latestFail = stats.latest_outcome !== null && stats.latest_outcome !== 'ok'

  return (
    <div className="grid grid-cols-2 sm:grid-cols-3 gap-2.5">
      <KpiCard
        label="当前延迟"
        value={
          stale ? '已过期'
            : latestFail && stats.latest_outcome ? TCP_OUTCOME_LABELS[stats.latest_outcome]
            : formatLatencyMs(stats.current_latency_us)
        }
        sub={
          stats.last_ok_latency_us !== null
            ? `最近成功 ${formatLatencyMs(stats.last_ok_latency_us)}${stats.last_ok_at ? ' · ' + timeFmt.format(stats.last_ok_at) : ''}`
            : '暂无记录'
        }
        tone={latestFail ? 'danger' : stale ? 'warn' : undefined}
      />
      <KpiCard
        label="均值"
        value={formatLatencyMs(stats.avg_latency_us)}
        sub={`最小 ${formatLatencyMs(stats.min_latency_us)} · 最大 ${formatLatencyMs(stats.max_latency_us)}`}
      />
      <KpiCard
        label="P95"
        value={fullRawWindow ? formatLatencyMs(stats.p95_latency_us) : '—'}
        sub={fullRawWindow ? `抖动 ${formatLatencyMs(stats.jitter_us)}` : '仅原始窗口'}
      />
      <KpiCard
        label="超时率"
        value={formatRatePct(stats.timeout_rate_pct, stats.timeout_n, stats.connection_n)}
        sub={`样本 N=${stats.connection_n}`}
        tone={(stats.timeout_rate_pct ?? 0) > 0 ? 'warn' : undefined}
      />
      <KpiCard
        label="失败率"
        value={formatRatePct(stats.failure_rate_pct, stats.connection_n - stats.ok_n, stats.connection_n)}
        sub={`拒绝 ${stats.refused_n} · 其他 ${stats.connect_error_n}`}
        tone={(stats.failure_rate_pct ?? 0) > 0 ? 'danger' : undefined}
      />
      <KpiCard
        label="DNS / 本地错误"
        value={`${stats.dns_error_n} / ${stats.local_error_n}`}
        sub={stats.effective_interval_ms ? `周期 ${Math.round(stats.effective_interval_ms / 1000)}s` : '—'}
      />
    </div>
  )
}
