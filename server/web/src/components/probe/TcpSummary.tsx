import type { TcpWindowStats } from '../../services/probes'
import { formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'

const timeFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })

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
    <div className="tcp-kpi-grid" aria-label="网络质量关键指标">
      <div className={'tcp-kpi-card' + (latestFail ? ' is-danger' : stale ? ' is-warn' : '')}>
        <span className="tcp-kpi-label">当前状态 / 延迟</span>
        <strong className="tcp-kpi-value">
          {stale
            ? '数据已过期'
            : latestFail && stats.latest_outcome
              ? TCP_OUTCOME_LABELS[stats.latest_outcome]
              : formatLatencyMs(stats.current_latency_us)}
        </strong>
        <span className="tcp-kpi-sub">
          {stats.last_ok_latency_us !== null
            ? `最近成功 ${formatLatencyMs(stats.last_ok_latency_us)}${stats.last_ok_at ? ' · ' + timeFmt.format(stats.last_ok_at) : ''}`
            : '暂无成功记录'}
        </span>
      </div>

      <div className="tcp-kpi-card">
        <span className="tcp-kpi-label">均值 / 最小 / 最大</span>
        <strong className="tcp-kpi-value">{formatLatencyMs(stats.avg_latency_us)}</strong>
        <span className="tcp-kpi-sub">
          最小 {formatLatencyMs(stats.min_latency_us)} · 最大 {formatLatencyMs(stats.max_latency_us)}
        </span>
      </div>

      <div className="tcp-kpi-card">
        <span className="tcp-kpi-label">P95 / 抖动</span>
        <strong className="tcp-kpi-value">
          {fullRawWindow ? formatLatencyMs(stats.p95_latency_us) : '—'}
        </strong>
        <span className="tcp-kpi-sub">
          {fullRawWindow
            ? `抖动 ${formatLatencyMs(stats.jitter_us)}${stats.jitter_pair_n > 0 ? `（${stats.jitter_pair_n} 对）` : '（无连续成功样本对）'}`
            : '仅在完整原始窗口计算'}
        </span>
      </div>

      <div className={'tcp-kpi-card' + ((stats.timeout_rate_pct ?? 0) > 0 ? ' is-warn' : '')}>
        <span className="tcp-kpi-label">TCP 超时率（丢包参考）</span>
        <strong className="tcp-kpi-value">
          {formatRatePct(stats.timeout_rate_pct, stats.timeout_n, stats.connection_n)}
        </strong>
        <span className="tcp-kpi-sub">仅统计 TCP 建连超时，拒绝连接不计超时</span>
      </div>

      <div className={'tcp-kpi-card' + ((stats.failure_rate_pct ?? 0) > 0 ? ' is-danger' : '')}>
        <span className="tcp-kpi-label">连接失败率</span>
        <strong className="tcp-kpi-value">
          {formatRatePct(stats.failure_rate_pct, stats.connection_n - stats.ok_n, stats.connection_n)}
        </strong>
        <span className="tcp-kpi-sub">
          连接样本 N={stats.connection_n}（拒绝 {stats.refused_n} · 其他 {stats.connect_error_n}）
        </span>
      </div>

      <div className="tcp-kpi-card">
        <span className="tcp-kpi-label">DNS / 本地错误</span>
        <strong className="tcp-kpi-value">
          {stats.dns_error_n} / {stats.local_error_n}
        </strong>
        <span className="tcp-kpi-sub">
          不计入连接分母 N{stats.effective_interval_ms ? ` · 实际周期 ${Math.round(stats.effective_interval_ms / 1000)}s` : ''}
        </span>
      </div>
    </div>
  )
}
