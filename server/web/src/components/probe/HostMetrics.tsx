import type { HostMetricsHistory, HostSnapshot } from '../../services/probes'
import { MfProgress } from '../../ui/Primitives'
import { TrafficPanel } from './TrafficPanel'

function formatGiBPair(usedStr: string | null | undefined, totalStr: string | null | undefined): { pct: number | null; text: string } {
  if (!usedStr || !totalStr) return { pct: null, text: '—' }
  const used = Number(usedStr)
  const total = Number(totalStr)
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return { pct: null, text: '—' }
  const pct = (used / total) * 100
  return {
    pct,
    text: `${(used / (1024 ** 3)).toFixed(1)} / ${(total / (1024 ** 3)).toFixed(1)} GiB`,
  }
}

function formatUptime(sec: number | null | undefined): string {
  if (sec === null || sec === undefined || !Number.isFinite(sec)) return '—'
  const h = Math.floor(sec / 3600)
  const m = Math.floor((sec % 3600) / 60)
  return `${h} 小时 ${m} 分`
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
    return (
      <div className="mf-card text-[13px]" style={{ color: 'var(--mf-muted)' }}>
        设备不支持主机资源采样
      </div>
    )
  }
  if (!hostEnabled) {
    return (
      <div className="mf-card text-[13px]" style={{ color: 'var(--mf-muted)' }}>
        请在上方开启「主机资源采样」
      </div>
    )
  }

  const cpuPct = latest?.cpu_pct !== null && latest?.cpu_pct !== undefined ? latest.cpu_pct : null
  const mem = formatGiBPair(latest?.mem_used_bytes, latest?.mem_total_bytes)
  const disk = formatGiBPair(latest?.disk_used_bytes, latest?.disk_total_bytes)

  const cpuTone = (cpuPct ?? 0) > 85 ? 'danger' : (cpuPct ?? 0) > 65 ? 'warn' : 'accent'

  return (
    <div className="flex flex-col gap-4">
      <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 tabular-nums">
        <div className="mf-card flex flex-col gap-2">
          <div className="text-[12px] font-medium" style={{ color: 'var(--mf-muted)' }}>CPU</div>
          <div className="text-[20px] font-bold leading-tight" style={{ color: 'var(--mf-ink)' }}>
            {cpuPct !== null ? `${cpuPct.toFixed(1)}%` : '—'}
          </div>
          <MfProgress value={cpuPct ?? 0} tone={cpuTone} />
        </div>

        <div className="mf-card flex flex-col gap-2">
          <div className="text-[12px] font-medium" style={{ color: 'var(--mf-muted)' }}>内存</div>
          <div className="text-[20px] font-bold leading-tight" style={{ color: 'var(--mf-ink)' }}>
            {mem.pct !== null ? `${mem.pct.toFixed(0)}%` : '—'}
          </div>
          <MfProgress value={mem.pct ?? 0} tone="ok" />
          <div className="text-[11px]" style={{ color: 'var(--mf-muted)' }}>{mem.text}</div>
        </div>

        <div className="mf-card flex flex-col gap-2">
          <div className="text-[12px] font-medium" style={{ color: 'var(--mf-muted)' }}>磁盘</div>
          <div className="text-[20px] font-bold leading-tight" style={{ color: 'var(--mf-ink)' }}>
            {disk.pct !== null ? `${disk.pct.toFixed(0)}%` : '—'}
          </div>
          <MfProgress value={disk.pct ?? 0} tone="accent" />
          <div className="text-[11px]" style={{ color: 'var(--mf-muted)' }}>{disk.text}</div>
        </div>

        <div className="mf-card flex flex-col gap-2">
          <div className="text-[12px] font-medium" style={{ color: 'var(--mf-muted)' }}>运行时长</div>
          <div className="text-[18px] font-bold leading-tight" style={{ color: 'var(--mf-ink)' }}>
            {formatUptime(latest?.uptime_s)}
          </div>
          <div className="text-[11px]" style={{ color: 'var(--mf-muted)' }}>
            周期 {latest ? `${Math.round(latest.period_ms / 1000)}s` : '—'}
          </div>
        </div>
      </div>

      <TrafficPanel latest={latest} points={history?.points ?? []} />
    </div>
  )
}
