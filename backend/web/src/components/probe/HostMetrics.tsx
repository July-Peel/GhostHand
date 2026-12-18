import type { HostMetricsHistory, HostSnapshot } from '../../services/probes'
import { TrafficPanel } from './TrafficPanel'

function formatGiBPair(usedStr: string | null | undefined, totalStr: string | null | undefined): string {
  if (!usedStr || !totalStr) return '—'
  const used = Number(usedStr)
  const total = Number(totalStr)
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return '—'
  const pct = ((used / total) * 100).toFixed(1)
  return `${(used / (1024 ** 3)).toFixed(1)} / ${(total / (1024 ** 3)).toFixed(1)} GiB（${pct}%）`
}

function formatUptime(sec: number | null | undefined): string {
  if (sec === null || sec === undefined || !Number.isFinite(sec)) return '—'
  const h = Math.floor(sec / 3600)
  const m = Math.floor((sec % 3600) / 60)
  return `${h} 小时 ${m} 分钟`
}

export function HostMetrics({
  hostEnabled,
  hostSupported,
  latest,
  history,
}: {
  hostEnabled: boolean
  hostSupported: boolean
  latest: HostSnapshot | null
  history: HostMetricsHistory | null
}) {
  if (!hostSupported) {
    return <p className="probe-empty-note">当前设备未声明主机资源采样能力（不影响 TCPing 监测）。</p>
  }
  if (!hostEnabled) {
    return <p className="probe-empty-note">主机资源采样默认关闭，可在上方勾选「主机资源采样（可选）」开启。</p>
  }

  return (
    <section className="host-metrics-section" aria-label="主机资源概览">
      <div className="tcp-kpi-grid">
        <div className="tcp-kpi-card">
          <span className="tcp-kpi-label">CPU 利用率</span>
          <strong className="tcp-kpi-value">
            {latest?.cpu_pct !== null && latest?.cpu_pct !== undefined ? `${latest.cpu_pct.toFixed(1)}%` : '—'}
          </strong>
          <span className="tcp-kpi-sub">计数纪元 {latest?.counter_epoch ?? '—'}</span>
        </div>
        <div className="tcp-kpi-card">
          <span className="tcp-kpi-label">物理内存</span>
          <strong className="tcp-kpi-value">{formatGiBPair(latest?.mem_used_bytes, latest?.mem_total_bytes)}</strong>
          <span className="tcp-kpi-sub">采样周期 {latest ? `${Math.round(latest.period_ms / 1000)}s` : '—'}</span>
        </div>
        <div className="tcp-kpi-card">
          <span className="tcp-kpi-label">磁盘占用</span>
          <strong className="tcp-kpi-value">{formatGiBPair(latest?.disk_used_bytes, latest?.disk_total_bytes)}</strong>
          <span className="tcp-kpi-sub">在线固定卷</span>
        </div>
        <div className="tcp-kpi-card">
          <span className="tcp-kpi-label">运行时长</span>
          <strong className="tcp-kpi-value">{formatUptime(latest?.uptime_s)}</strong>
          <span className="tcp-kpi-sub">主机采样与 TCPing 独立编号</span>
        </div>
      </div>

      <TrafficPanel latest={latest} points={history?.points ?? []} />
    </section>
  )
}
