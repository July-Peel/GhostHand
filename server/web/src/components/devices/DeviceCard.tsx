import { Activity, AlertTriangle, ArrowDown, ArrowUp, Info, Mail, MessageSquare } from 'lucide-react'
import type {
  Device,
  DeviceCardBarPoint,
  DeviceCardTargetSummary,
  DeviceProbeHostSnapshot,
  DeviceProbeSummary,
} from '../../api'
import { DeviceIdentity } from './DeviceIdentity'
import { StatusLine } from './StatusLine'
import { formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'
import { useProbeStore } from '../../state/probeStore'
import { MfBadge, MfButton, MfProgress } from '../../ui/Primitives'

const shortTime = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
const BAR_SLOT_COUNT = 22
const MAX_CARD_PROBES = 3

export function formatBytesAuto(raw: string | number | null | undefined): string {
  if (raw === null || raw === undefined) return '—'
  const n = typeof raw === 'number' ? raw : Number(raw)
  if (!Number.isFinite(n) || n < 0) return '—'
  if (n >= 1024 ** 4) return `${(n / (1024 ** 4)).toFixed(2)} TB`
  if (n >= 1024 ** 3) return `${(n / (1024 ** 3)).toFixed(n >= 100 * 1024 ** 3 ? 1 : 2)} GB`
  if (n >= 1024 ** 2) return `${(n / (1024 ** 2)).toFixed(n >= 100 * 1024 ** 2 ? 1 : 2)} MB`
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${Math.round(n)} B`
}

function formatBytesPair(usedRaw: string | null | undefined, totalRaw: string | null | undefined): { pct: number | null; text: string } {
  if (!usedRaw || !totalRaw) return { pct: null, text: '—' }
  const used = Number(usedRaw)
  const total = Number(totalRaw)
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return { pct: null, text: '—' }
  const pct = Math.max(0, Math.min(100, (used / total) * 100))
  const unit = total >= 1024 ** 3 ? 'GB' : 'MB'
  const div = unit === 'GB' ? 1024 ** 3 : 1024 ** 2
  return {
    pct,
    text: `${(used / div).toFixed(1)} / ${(total / div).toFixed(1)} ${unit}`,
  }
}

export function formatRateBps(bps: number | null | undefined): string {
  if (bps === null || bps === undefined || !Number.isFinite(bps) || bps < 0) return '0 B/s'
  const bytesPerSec = bps / 8
  if (bytesPerSec >= 1024 ** 3) return `${(bytesPerSec / (1024 ** 3)).toFixed(2)} GB/s`
  if (bytesPerSec >= 1024 ** 2) return `${(bytesPerSec / (1024 ** 2)).toFixed(1)} MB/s`
  if (bytesPerSec >= 1024) return `${(bytesPerSec / 1024).toFixed(1)} KB/s`
  return `${Math.round(bytesPerSec)} B/s`
}

function formatUptimeBadge(sec: number | null | undefined): string | null {
  if (sec === null || sec === undefined || !Number.isFinite(sec) || sec < 0) return null
  const days = Math.floor(sec / 86400)
  if (days >= 1) return `${days}天`
  const hours = Math.floor(sec / 3600)
  if (hours >= 1) return `${hours}小时`
  return `${Math.max(1, Math.floor(sec / 60))}分`
}

function barTone(bar: DeviceCardBarPoint | null): string {
  if (!bar) return 'empty'
  if (bar.outcome !== 'ok') return 'err'
  if (bar.latency_ms !== null && bar.latency_ms >= 180) return 'warn'
  return 'ok'
}

function HeartbeatBars({ bars }: { bars: DeviceCardBarPoint[] }) {
  const trimmed = bars.slice(-BAR_SLOT_COUNT)
  const padCount = Math.max(0, BAR_SLOT_COUNT - trimmed.length)
  const slots: (DeviceCardBarPoint | null)[] = [
    ...Array<null>(padCount).fill(null),
    ...trimmed,
  ]
  return (
    <span className="gh-hb-strip" aria-hidden="true">
      {slots.map((slot, i) => (
        <i key={i} className="gh-hb-bar" data-tone={barTone(slot)} />
      ))}
    </span>
  )
}

function HostMiniPanel({ host }: { host: DeviceProbeHostSnapshot }) {
  const cpuPct = host.cpu_pct !== null && Number.isFinite(host.cpu_pct)
    ? Math.max(0, Math.min(100, host.cpu_pct))
    : null
  const mem = formatBytesPair(host.mem_used_bytes, host.mem_total_bytes)
  const disk = formatBytesPair(host.disk_used_bytes, host.disk_total_bytes)

  const hasTrafficSummary =
    host.month_rx_bytes !== undefined && host.month_rx_bytes !== null &&
    host.month_tx_bytes !== undefined && host.month_tx_bytes !== null
  const rxCumulative = host.traffic_total_rx_bytes ?? host.rx_total_bytes
  const txCumulative = host.traffic_total_tx_bytes ?? host.tx_total_bytes

  return (
    <div className="flex flex-col gap-2 text-left">
      <div className="grid grid-cols-3 gap-2.5">
        <div className="flex flex-col gap-1 min-w-0">
          <div className="flex items-center justify-between text-[11.5px]">
            <span style={{ color: 'var(--mf-muted)' }}>CPU</span>
            <span className="font-semibold tabular-nums" style={{ color: 'var(--mf-ink)' }}>
              {cpuPct !== null ? `${cpuPct.toFixed(cpuPct < 10 ? 1 : 0)}%` : '—'}
            </span>
          </div>
          <MfProgress value={cpuPct ?? 0} tone={(cpuPct ?? 0) > 85 ? 'danger' : (cpuPct ?? 0) > 65 ? 'warn' : 'accent'} />
        </div>

        <div className="flex flex-col gap-1 min-w-0">
          <div className="flex items-center justify-between text-[11.5px]">
            <span style={{ color: 'var(--mf-muted)' }}>内存</span>
            <span className="font-semibold tabular-nums" style={{ color: 'var(--mf-ink)' }}>
              {mem.pct !== null ? `${Math.round(mem.pct)}%` : '—'}
            </span>
          </div>
          <MfProgress value={mem.pct ?? 0} tone={(mem.pct ?? 0) > 85 ? 'warn' : 'ok'} />
          <div className="text-[10.5px] truncate tabular-nums" style={{ color: 'var(--mf-muted)' }}>{mem.text}</div>
        </div>

        <div className="flex flex-col gap-1 min-w-0">
          <div className="flex items-center justify-between text-[11.5px]">
            <span style={{ color: 'var(--mf-muted)' }}>磁盘</span>
            <span className="font-semibold tabular-nums" style={{ color: 'var(--mf-ink)' }}>
              {disk.pct !== null ? `${Math.round(disk.pct)}%` : '—'}
            </span>
          </div>
          <MfProgress value={disk.pct ?? 0} tone={(disk.pct ?? 0) > 90 ? 'danger' : 'down'} />
          <div className="text-[10.5px] truncate tabular-nums" style={{ color: 'var(--mf-muted)' }}>{disk.text}</div>
        </div>
      </div>

      <div className="grid grid-cols-2 gap-2 text-[11.5px] tabular-nums pt-0.5">
        <div className="flex flex-col min-w-0">
          <span className="inline-flex items-center gap-1 min-w-0 truncate">
            <ArrowDown size={12} className="flex-none" style={{ color: 'var(--mf-down)' }} />
            <strong className="font-semibold" style={{ color: 'var(--mf-ink)' }}>{formatRateBps(host.rx_bps)}</strong>
          </span>
          <span
            className="text-[10.5px] truncate"
            style={{ color: 'var(--mf-muted)' }}
            title={
              hasTrafficSummary
                ? `下行 · 今日 ${formatBytesAuto(host.today_rx_bytes)} · 本月 ${formatBytesAuto(host.month_rx_bytes)} · 累计 ${formatBytesAuto(rxCumulative)}`
                : `下行累计 ${formatBytesAuto(host.rx_total_bytes)}`
            }
          >
            {hasTrafficSummary
              ? `(月 ${formatBytesAuto(host.month_rx_bytes)} · 总 ${formatBytesAuto(rxCumulative)})`
              : `(${formatBytesAuto(host.rx_total_bytes)})`}
          </span>
        </div>
        <div className="flex flex-col items-end min-w-0 text-right">
          <span className="inline-flex items-center gap-1 min-w-0 truncate">
            <ArrowUp size={12} className="flex-none" style={{ color: 'var(--mf-up)' }} />
            <strong className="font-semibold" style={{ color: 'var(--mf-ink)' }}>{formatRateBps(host.tx_bps)}</strong>
          </span>
          <span
            className="text-[10.5px] truncate max-w-full"
            style={{ color: 'var(--mf-muted)' }}
            title={
              hasTrafficSummary
                ? `上行 · 今日 ${formatBytesAuto(host.today_tx_bytes)} · 本月 ${formatBytesAuto(host.month_tx_bytes)} · 累计 ${formatBytesAuto(txCumulative)}`
                : `上行累计 ${formatBytesAuto(host.tx_total_bytes)}`
            }
          >
            {hasTrafficSummary
              ? `(月 ${formatBytesAuto(host.month_tx_bytes)} · 总 ${formatBytesAuto(txCumulative)})`
              : `(${formatBytesAuto(host.tx_total_bytes)})`}
          </span>
        </div>
      </div>
    </div>
  )
}

export function DeviceCard({
  device,
  showGroup = false,
  focused,
  cardRef,
  draggable = false,
  isPlaceholder = false,
  isBlockedTarget = false,
  isOverlay = false,
  onOpenDetail,
  onOpenChat,
  onOpenProbe,
  onOpenSms,
}: {
  device: Device
  showGroup?: boolean
  focused?: boolean
  cardRef?: (el: HTMLDivElement | null) => void
  draggable?: boolean
  isPlaceholder?: boolean
  isBlockedTarget?: boolean
  isOverlay?: boolean
  onOpenDetail: (device: Device) => void
  onOpenChat: (device: Device) => void
  onOpenProbe: (device: Device, targetId?: string | null, tab?: 'host' | 'latency') => void
  onOpenSms: (device: Device) => void
}) {
  const liveSummary = useProbeStore(state => state.summaries[device.id])
  const liveHost = useProbeStore(state => state.hostSnapshots[device.id] ?? null)
  const probe: DeviceProbeSummary | undefined = liveSummary ?? device.probe
  const tcp = probe?.tcp_summary ?? null

  const effectiveHost: DeviceProbeHostSnapshot | null = (() => {
    if (!probe?.enabled || !probe.host_enabled) return null
    const candidates = [liveHost, probe.latest_host ?? null].filter(
      (h): h is DeviceProbeHostSnapshot => h !== null && h.revision === probe.revision,
    )
    if (candidates.length === 0) return probe.latest_host ?? null
    candidates.sort((a, b) => b.received_at - a.received_at)
    return candidates[0]
  })()

  const cardTargets: DeviceCardTargetSummary[] = (() => {
    if (probe?.targets && probe.targets.length > 0) return probe.targets
    if (tcp && tcp.representative_target_id) {
      return [{
        target_id: tcp.representative_target_id,
        label: tcp.representative_label || tcp.representative_endpoint || 'TCPing',
        endpoint: tcp.representative_endpoint || '',
        color: '#18a3ba',
        latest_outcome: tcp.latest_outcome,
        current_latency_us: tcp.current_latency_us,
        last_ok_latency_us: tcp.last_ok_latency_us,
        timeout_rate_pct: tcp.timeout_rate_pct,
        failure_rate_pct: tcp.failure_rate_pct,
        recent_bars: tcp.sparkline_ms.map((ms, idx) => ({
          ts: idx,
          outcome: ms !== null ? 'ok' : 'timeout',
          latency_ms: ms,
        })),
      }]
    }
    return []
  })()

  const visibleCardTargets = cardTargets.slice(0, MAX_CARD_PROBES)
  const isSSH = Boolean(device.ssh_managed)
  const subtitle = [showGroup && (device.group || '未分组'), device.os_version || device.arch].filter(Boolean).join(' · ')
  const isLegacyServer = probe === undefined
  const isLegacyAgent = !isSSH && !isLegacyServer && !probe.supported
  const canOpenProbe = !isSSH && !device.is_demo && !device.revoked && !isLegacyAgent
  const canOpenSms = !isSSH && !device.is_demo && !device.revoked && device.platform === 'android'
  const isStale = probe?.status === 'stale'
  const uptimeLabel = formatUptimeBadge(effectiveHost?.uptime_s)
  const hasAnyProbeContent = Boolean(effectiveHost) || visibleCardTargets.length > 0

  return (
    <div
      ref={cardRef}
      data-device-card={isOverlay ? undefined : device.id}
      data-sortable-id={draggable && !isOverlay ? device.id : undefined}
      className="mf-card flex flex-col gap-3 transition-all"
      style={{
        background: isPlaceholder ? 'var(--mf-info-bg)' : 'var(--mf-card)',
        borderColor: isPlaceholder
          ? 'var(--mf-accent)'
          : isBlockedTarget
            ? 'var(--mf-warn)'
            : focused && !isOverlay
              ? 'var(--mf-accent)'
              : 'var(--mf-border)',
        borderStyle: isPlaceholder ? 'dashed' : 'solid',
        boxShadow: isOverlay ? 'var(--mf-shadow-lg)' : 'var(--mf-shadow)',
        opacity: isPlaceholder ? 0.45 : device.revoked ? 0.72 : 1,
        willChange: draggable && !isOverlay ? 'transform' : undefined,
      }}
    >
      <div
        data-drag-handle={draggable && !isOverlay ? 'true' : undefined}
        title={draggable && !isOverlay ? '按住此处可拖拽排序' : undefined}
        className="flex items-start justify-between gap-2.5 select-none"
        style={draggable && !isOverlay ? { cursor: 'grab', touchAction: 'none' } : undefined}
      >
        <div className="flex items-center gap-2.5 min-w-0 flex-1">
          <DeviceIdentity device={device} />
          <div className="min-w-0 flex-1">
            <button
              type="button"
              className="device-card-name-btn block max-w-full border-0 bg-transparent p-0 text-left cursor-pointer hover:underline"
              onClick={() => onOpenDetail(device)}
            >
              <span className="block text-[14.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
                {device.name}
              </span>
            </button>
            <div className="text-[12px] truncate" style={{ color: 'var(--mf-muted)' }} title={subtitle}>
              {subtitle || '—'}
            </div>
          </div>
        </div>

        <div className="flex items-center gap-1.5 flex-none">
          {uptimeLabel && <MfBadge tone="ok" size="sm">{uptimeLabel}</MfBadge>}
          {device.is_demo && <MfBadge tone="muted" size="sm">模拟</MfBadge>}
        </div>
      </div>

      <div className="flex items-center justify-between gap-2">
        <div className="min-w-0 flex-1">
          <StatusLine device={device} />
        </div>
        <div className="flex items-center gap-1 flex-none">
          <button
            type="button"
            className="mf-icon-btn sm"
            title="对话"
            aria-label={`与 ${device.name} 对话`}
            onClick={() => onOpenChat(device)}
          >
            <MessageSquare size={14} />
          </button>
          {canOpenProbe && (
            <button
              type="button"
              className="mf-icon-btn sm"
              title="探针"
              aria-label={`查看 ${device.name} 探针`}
              onClick={() => onOpenProbe(device, null, 'latency')}
            >
              <Activity size={14} />
            </button>
          )}
          <button
            type="button"
            className="mf-icon-btn sm"
            title="详情"
            aria-label={`查看 ${device.name} 详情`}
            onClick={() => onOpenDetail(device)}
          >
            <Info size={14} />
          </button>
          {canOpenSms && (
            <button
              type="button"
              className="mf-icon-btn sm"
              title="短信"
              aria-label={`查看 ${device.name} 短信`}
              onClick={() => onOpenSms(device)}
            >
              <Mail size={14} />
            </button>
          )}
        </div>
      </div>

      <div className="flex-1" style={{ opacity: isStale ? 0.7 : 1 }}>
        {isSSH ? (
          <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>SSH 托管节点</div>
        ) : isLegacyServer || isLegacyAgent ? (
          <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>暂不支持探针</div>
        ) : !probe.enabled ? (
          <div className="flex items-center justify-between gap-2">
            <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>探针未开启</span>
            <MfButton size="xs" variant="ghost" onClick={() => onOpenProbe(device, null, 'latency')}>配置</MfButton>
          </div>
        ) : probe.status === 'pending' && probe.reason === 'no_targets' && !effectiveHost ? (
          <div className="flex items-center justify-between gap-2">
            <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>未选监测目标</span>
            <MfButton size="xs" variant="ghost" onClick={() => onOpenProbe(device, null, 'latency')}>选择</MfButton>
          </div>
        ) : hasAnyProbeContent ? (
          <div className="flex flex-col gap-2">
            {effectiveHost && (
              <button
                type="button"
                className="w-full border-0 bg-transparent p-0 cursor-pointer"
                onClick={() => onOpenProbe(device, null, 'host')}
              >
                <HostMiniPanel host={effectiveHost} />
              </button>
            )}

            {visibleCardTargets.length > 0 && (
              <div className="flex flex-col gap-1">
                {visibleCardTargets.map(target => {
                  const abnormal = target.latest_outcome !== null && target.latest_outcome !== 'ok'
                  const lossPct = target.failure_rate_pct ?? target.timeout_rate_pct
                  const rttText = isStale
                    ? '过期'
                    : abnormal
                      ? TCP_OUTCOME_LABELS[target.latest_outcome!]
                      : target.current_latency_us !== null
                        ? `${Math.round(target.current_latency_us / 1000)} ms`
                        : target.last_ok_latency_us !== null
                          ? formatLatencyMs(target.last_ok_latency_us)
                          : '—'
                  return (
                    <button
                      key={target.target_id}
                      type="button"
                      onClick={() => onOpenProbe(device, target.target_id, 'latency')}
                      title={`${target.label} (${target.endpoint})`}
                      className="flex items-center justify-between gap-2 w-full px-2 py-1 rounded-[8px] border-0 cursor-pointer transition-colors hover:brightness-95"
                      style={{ background: 'var(--mf-card-subtle)' }}
                    >
                      <span className="text-[12px] font-medium truncate max-w-[90px]" style={{ color: 'var(--mf-ink)' }}>
                        {target.label}
                      </span>
                      <HeartbeatBars bars={target.recent_bars} />
                      <span className="inline-flex items-center gap-1 tabular-nums flex-none text-[12px] font-semibold">
                        <span style={{ color: abnormal ? 'var(--mf-danger-fg)' : 'var(--mf-ink)' }}>{rttText}</span>
                        {lossPct !== null && lossPct !== undefined && lossPct > 0 && (
                          <span className="text-[10.5px]" style={{ color: 'var(--mf-warn-fg)' }}>{Math.round(lossPct)}%</span>
                        )}
                      </span>
                    </button>
                  )
                })}
              </div>
            )}

            {isStale && probe.last_sample_at && (
              <div className="flex items-center gap-1.5 text-[11.5px]" style={{ color: 'var(--mf-warn-fg)' }}>
                <AlertTriangle size={12} />
                <span>数据过期 · {shortTime.format(probe.last_sample_at)}</span>
              </div>
            )}
            {!isStale && tcp && tcp.abnormal_target_count > 0 && cardTargets.length === 0 && (
              <div className="text-[11.5px]" style={{ color: 'var(--mf-warn-fg)' }}>
                5分超时率 {formatRatePct(tcp.timeout_rate_pct, tcp.timeout_n, tcp.connection_n)}
              </div>
            )}
          </div>
        ) : (
          <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>等待采样…</div>
        )}
      </div>
    </div>
  )
}
