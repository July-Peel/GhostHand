import type { HostHistoryPoint, HostSnapshot } from '../../services/probes'
import { bpsToMBps } from '../../services/probes'
import { formatBytesAuto } from '../devices/DeviceCard'

function formatMBps(bps: number | null | undefined): string {
  const val = bpsToMBps(bps)
  if (val === null) return '—'
  return `${val.toFixed(2)} MB/s`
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

  const items: { label: string; value: string; sub?: string; color?: string }[] = [
    { label: '当前下行', value: formatMBps(latest?.rx_bps), color: 'var(--mf-down)' },
    { label: '当前上行', value: formatMBps(latest?.tx_bps), color: 'var(--mf-up)' },
    { label: '峰值下行', value: formatMBps(peak('rx_bps')), color: 'var(--mf-down)' },
    { label: '峰值上行', value: formatMBps(peak('tx_bps')), color: 'var(--mf-up)' },
    {
      label: '今日流量',
      value: latest?.today_rx_bytes != null || latest?.today_tx_bytes != null
        ? `↓ ${formatBytesAuto(latest?.today_rx_bytes)} · ↑ ${formatBytesAuto(latest?.today_tx_bytes)}`
        : '—',
    },
    {
      label: '本月流量',
      value: latest?.month_rx_bytes != null || latest?.month_tx_bytes != null
        ? `↓ ${formatBytesAuto(latest?.month_rx_bytes)} · ↑ ${formatBytesAuto(latest?.month_tx_bytes)}`
        : '—',
    },
    {
      label: '持久化累计',
      value: latest?.traffic_total_rx_bytes != null || latest?.traffic_total_tx_bytes != null
        ? `↓ ${formatBytesAuto(latest?.traffic_total_rx_bytes)} · ↑ ${formatBytesAuto(latest?.traffic_total_tx_bytes)}`
        : '—',
      sub: '跨重启持久化统计',
    },
    {
      label: '开机累计',
      value: latest?.rx_total_bytes != null || latest?.tx_total_bytes != null
        ? `↓ ${formatBytesAuto(latest?.rx_total_bytes)} · ↑ ${formatBytesAuto(latest?.tx_total_bytes)}`
        : '—',
      sub: '网卡本次开机计数器',
    },
  ]

  return (
    <div className="mf-card flex flex-col gap-3">
      <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>网络吞吐</div>
      <div className="grid grid-cols-2 sm:grid-cols-4 gap-2.5 tabular-nums">
        {items.map(item => (
          <div key={item.label} className="mf-card-subtle flex flex-col gap-0.5">
            <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{item.label}</div>
            <div
              className="text-[14px] font-semibold truncate"
              title={item.value}
              style={{ color: item.value === '—' ? 'var(--mf-muted)' : (item.color ?? 'var(--mf-ink)') }}
            >
              {item.value}
            </div>
            {item.sub && (
              <div className="text-[10.5px]" style={{ color: 'var(--mf-muted)' }}>{item.sub}</div>
            )}
          </div>
        ))}
      </div>
    </div>
  )
}
