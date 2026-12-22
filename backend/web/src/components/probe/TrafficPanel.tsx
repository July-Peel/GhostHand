import type { HostHistoryPoint, HostSnapshot } from '../../services/probes'
import { bpsToMBps } from '../../services/probes'

function formatMBps(bps: number | null | undefined): string {
  const val = bpsToMBps(bps)
  if (val === null) return '—'
  return `${val.toFixed(2)} MB/s`
}

function formatGiB(bytesStr: string | null | undefined): string {
  if (!bytesStr) return '—'
  const num = Number(bytesStr)
  if (!Number.isFinite(num)) return bytesStr + ' B'
  return `${(num / (1024 ** 3)).toFixed(2)} GiB`
}

export function TrafficPanel({
  latest,
  points,
}: {
  latest: HostSnapshot | null
  points: HostHistoryPoint[]
}) {
  function peak(field: 'rx_bps' | 'tx_bps') {
    return points.reduce<number | null>((max, point) => {
      const rate = point[field]
      return rate !== null && Number.isFinite(rate) && (max === null || rate > max) ? rate : max
    }, null)
  }

  return (
    <div className="host-traffic-panel">
      <h4>网络吞吐（可选主机采样）</h4>
      <dl className="host-kv-grid">
        <div><dt>当前下行</dt><dd>{formatMBps(latest?.rx_bps)}</dd></div>
        <div><dt>当前上行</dt><dd>{formatMBps(latest?.tx_bps)}</dd></div>
        <div><dt>窗口峰值下行</dt><dd>{formatMBps(peak('rx_bps'))}</dd></div>
        <div><dt>窗口峰值上行</dt><dd>{formatMBps(peak('tx_bps'))}</dd></div>
        <div><dt>累计接收</dt><dd>{formatGiB(latest?.rx_total_bytes)}</dd></div>
        <div><dt>累计发送</dt><dd>{formatGiB(latest?.tx_total_bytes)}</dd></div>
      </dl>
      <p className="probe-methodology-note">换算口径：MB/s = bps ÷ 8 ÷ 1,000,000；权限不足或未知项显示为“—”，不以 0 代替。</p>
    </div>
  )
}
