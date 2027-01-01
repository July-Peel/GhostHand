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

  const items: { label: string; value: string; color?: string }[] = [
    { label: '当前下行', value: formatMBps(latest?.rx_bps), color: 'var(--mf-down)' },
    { label: '当前上行', value: formatMBps(latest?.tx_bps), color: 'var(--mf-up)' },
    { label: '峰值下行', value: formatMBps(peak('rx_bps')), color: 'var(--mf-down)' },
    { label: '峰值上行', value: formatMBps(peak('tx_bps')), color: 'var(--mf-up)' },
    { label: '累计接收', value: formatGiB(latest?.rx_total_bytes) },
    { label: '累计发送', value: formatGiB(latest?.tx_total_bytes) },
  ]

  return (
    <div className="mf-card flex flex-col gap-3">
      <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>网络吞吐</div>
      <div className="grid grid-cols-2 sm:grid-cols-3 gap-2.5 tabular-nums">
        {items.map(item => (
          <div key={item.label} className="mf-card-subtle flex flex-col gap-0.5">
            <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{item.label}</div>
            <div
              className="text-[15px] font-semibold"
              style={{ color: item.value === '—' ? 'var(--mf-muted)' : (item.color ?? 'var(--mf-ink)') }}
            >
              {item.value}
            </div>
          </div>
        ))}
      </div>
    </div>
  )
}
