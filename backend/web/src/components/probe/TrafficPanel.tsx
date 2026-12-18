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
  const validPoints = points.filter(p => p.rx_bps !== null || p.tx_bps !== null)
  const peakRx = validPoints.reduce((acc, p) => Math.max(acc, p.rx_bps ?? 0), 0)
  const peakTx = validPoints.reduce((acc, p) => Math.max(acc, p.tx_bps ?? 0), 0)

  return (
    <div className="host-traffic-panel">
      <h4>网络吞吐（可选主机采样）</h4>
      <dl className="host-kv-grid">
        <div><dt>当前下行</dt><dd>{formatMBps(latest?.rx_bps)}</dd></div>
        <div><dt>当前上行</dt><dd>{formatMBps(latest?.tx_bps)}</dd></div>
        <div><dt>窗口峰值下行</dt><dd>{validPoints.length > 0 ? formatMBps(peakRx) : '—'}</dd></div>
        <div><dt>窗口峰值上行</dt><dd>{validPoints.length > 0 ? formatMBps(peakTx) : '—'}</dd></div>
        <div><dt>累计接收</dt><dd>{formatGiB(latest?.rx_total_bytes)}</dd></div>
        <div><dt>累计发送</dt><dd>{formatGiB(latest?.tx_total_bytes)}</dd></div>
      </dl>
      <p className="probe-methodology-note">换算口径：MB/s = bps ÷ 8 ÷ 1,000,000；权限不足或未知项显示为“—”，不以 0 代替。</p>
    </div>
  )
}
