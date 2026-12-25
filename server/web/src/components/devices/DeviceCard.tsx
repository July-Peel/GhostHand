import { Activity, AlertTriangle, ArrowDown, ArrowUp, Info, MessageSquare } from 'lucide-react'
import type {
  Device,
  DeviceCardBarPoint,
  DeviceCardTargetSummary,
  DeviceProbeHostSnapshot,
  DeviceProbeSummary,
} from '../../api'
import { PinSpotlightCard } from '../pin-ui/PinSpotlightCard'
import { DeviceIdentity } from './DeviceIdentity'
import { StatusLine } from './StatusLine'
import { formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'
import { useProbeStore } from '../../state/probeStore'

const shortTime = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
const BAR_SLOT_COUNT = 26

function formatBytesAuto(raw: string | number | null | undefined): string {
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
    text: `${(used / div).toFixed(2)} / ${(total / div).toFixed(2)} ${unit}`,
  }
}

function formatRateBps(bps: number | null | undefined): string {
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
  if (days >= 1) return `${days} 天`
  const hours = Math.floor(sec / 3600)
  if (hours >= 1) return `${hours} 小时`
  const mins = Math.max(1, Math.floor(sec / 60))
  return `${mins} 分钟`
}

function barToneClass(bar: DeviceCardBarPoint | null): string {
  if (!bar) return 'is-empty'
  if (bar.outcome !== 'ok') return 'is-err'
  if (bar.latency_ms !== null && bar.latency_ms >= 180) return 'is-warn'
  return 'is-ok'
}

function HeartbeatBars({ bars }: { bars: DeviceCardBarPoint[] }) {
  const trimmed = bars.slice(-BAR_SLOT_COUNT)
  const padCount = Math.max(0, BAR_SLOT_COUNT - trimmed.length)
  const slots: (DeviceCardBarPoint | null)[] = [
    ...Array<null>(padCount).fill(null),
    ...trimmed,
  ]
  return (
    <span className="card-hb-strip" aria-hidden="true">
      {slots.map((slot, i) => (
        <i key={i} className={`card-hb-bar ${barToneClass(slot)}`} />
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

  return (
    <div className="card-host-panel">
      <div className="card-host-bars-grid">
        <div className="card-host-metric">
          <div className="card-host-metric-head">
            <span>CPU</span>
            <strong>{cpuPct !== null ? `${cpuPct.toFixed(cpuPct < 10 ? 1 : 0)} %` : '—'}</strong>
          </div>
          <div className="card-host-track">
            <i className="card-host-fill" style={{ width: `${cpuPct ?? 0}%` }} />
          </div>
        </div>

        <div className="card-host-metric">
          <div className="card-host-metric-head">
            <span>内存</span>
            <strong>{mem.pct !== null ? `${Math.round(mem.pct)} %` : '—'}</strong>
          </div>
          <div className="card-host-track">
            <i className="card-host-fill" style={{ width: `${mem.pct ?? 0}%` }} />
          </div>
          <span className="card-host-sub">{mem.text}</span>
        </div>

        <div className="card-host-metric is-wide">
          <div className="card-host-metric-head">
            <span>硬盘</span>
            <strong>{disk.pct !== null ? `${Math.round(disk.pct)} %` : '—'}</strong>
          </div>
          <div className="card-host-track">
            <i className="card-host-fill" style={{ width: `${disk.pct ?? 0}%` }} />
          </div>
          <span className="card-host-sub">{disk.text}</span>
        </div>
      </div>

      <div className="card-host-traffic">
        <div className="card-host-traffic-col">
          <span className="card-traffic-speed">
            <ArrowDown size={11} aria-hidden="true" />
            <strong>{formatRateBps(host.rx_bps)}</strong>
          </span>
          <span className="card-traffic-total">
            <ArrowDown size={10} aria-hidden="true" />
            累计 {formatBytesAuto(host.rx_total_bytes)}
          </span>
        </div>
        <div className="card-host-traffic-col">
          <span className="card-traffic-speed">
            <ArrowUp size={11} aria-hidden="true" />
            <strong>{formatRateBps(host.tx_bps)}</strong>
          </span>
          <span className="card-traffic-total">
            <ArrowUp size={10} aria-hidden="true" />
            累计 {formatBytesAuto(host.tx_total_bytes)}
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
  index = 0,
  onOpenDetail,
  onOpenChat,
  onOpenProbe,
}: {
  device: Device
  showGroup?: boolean
  focused?: boolean
  index?: number
  onOpenDetail: (device: Device) => void
  onOpenChat: (device: Device) => void
  onOpenProbe: (device: Device, targetId?: string | null, tab?: 'host' | 'latency') => void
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
        color: '#38bdf8',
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

  const isSSH = Boolean(device.ssh_managed)
  const subtitle = [showGroup && (device.group || '未分组'), device.os_version || device.arch].filter(Boolean).join(' · ')
  const isLegacyServer = probe === undefined
  const isLegacyAgent = !isSSH && !isLegacyServer && !probe.supported
  const canOpenProbe = !isSSH && !device.is_demo && !device.revoked && !isLegacyAgent

  const isStale = probe?.status === 'stale'
  const uptimeLabel = formatUptimeBadge(effectiveHost?.uptime_s)
  const hasAnyProbeContent = Boolean(effectiveHost) || cardTargets.length > 0

  return (
    <PinSpotlightCard
      className={'device-card' + (device.revoked ? ' is-revoked' : '') + (probe?.enabled ? ' is-probe-active' : '')}
      dataDeviceCard={device.id}
      focused={focused}
      index={index}
    >
      <header className="device-card-head">
        <DeviceIdentity device={device} />
        <div className="device-card-title">
          <button
            type="button"
            className="device-card-name-btn"
            onClick={() => onOpenDetail(device)}
          >
            {device.name}
          </button>
          <p className="device-card-os" title={subtitle}>{subtitle}</p>
        </div>
        {uptimeLabel && (
          <span className="card-uptime-pill" title="节点连续运行时长">
            <i className="card-uptime-dot" aria-hidden="true" />
            {uptimeLabel}
          </span>
        )}
        {device.is_demo && <span className="demo-label">模拟</span>}
      </header>

      <StatusLine device={device} />

      <div className="device-card-body">
        {isSSH ? (
          <p className="card-probe-muted">SSH 接入不支持探针</p>
        ) : isLegacyServer ? (
          <p className="card-probe-muted">当前版本未提供探针</p>
        ) : isLegacyAgent ? (
          <p className="card-probe-muted">
            {probe.reason === 'capability_unknown' ? '探针能力待确认，请升级 Core' : '旧版 Core 暂不支持探针，请升级'}
          </p>
        ) : !probe.enabled ? (
          <div className="card-probe-disabled">
            <span>网络探针未开启</span>
            <button type="button" className="text-button" onClick={() => onOpenProbe(device, null, 'latency')}>
              配置目标
            </button>
          </div>
        ) : probe.status === 'pending' && probe.reason === 'no_targets' && !effectiveHost ? (
          <div className="card-probe-disabled">
            <span>尚未选择 TCPing 目标</span>
            <button type="button" className="text-button" onClick={() => onOpenProbe(device, null, 'latency')}>
              勾选目标
            </button>
          </div>
        ) : hasAnyProbeContent ? (
          <div className={'card-monitor-box' + (isStale ? ' is-stale' : '')}>
            {effectiveHost && (
              <div
                className="card-host-clickable"
                role="button"
                tabIndex={0}
                onClick={() => onOpenProbe(device, null, 'host')}
                onKeyDown={e => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    onOpenProbe(device, null, 'host')
                  }
                }}
              >
                <HostMiniPanel host={effectiveHost} />
              </div>
            )}

            {cardTargets.length > 0 && (
              <div className="card-net-rows">
                {cardTargets.map(target => {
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
                      className={'card-net-row' + (abnormal ? ' is-abnormal' : '')}
                      onClick={() => onOpenProbe(device, target.target_id, 'latency')}
                      title={`${target.label} (${target.endpoint}) · 点击查看延迟折线图`}
                    >
                      <span className="card-net-label">{target.label}</span>
                      <HeartbeatBars bars={target.recent_bars} />
                      <span className="card-net-val">
                        <strong className={abnormal ? 'is-danger' : undefined}>{rttText}</strong>
                        {lossPct !== null && lossPct !== undefined && lossPct > 0 && (
                          <em className="card-net-loss">{Math.round(lossPct)}%</em>
                        )}
                      </span>
                    </button>
                  )
                })}
              </div>
            )}

            {isStale && probe.last_sample_at && (
              <p className="card-probe-stale-time">
                <AlertTriangle size={11} aria-hidden="true" /> 数据已过期 · 最后采样 {shortTime.format(probe.last_sample_at)}
              </p>
            )}
            {!isStale && tcp && tcp.abnormal_target_count > 0 && cardTargets.length === 0 && (
              <p className="card-probe-stale-time">
                5分超时率 {formatRatePct(tcp.timeout_rate_pct, tcp.timeout_n, tcp.connection_n)}
              </p>
            )}
          </div>
        ) : (
          <p className="card-probe-muted">探针已开启，等待首个采样结果…</p>
        )}
      </div>

      <footer className="device-card-actions">
        <button type="button" className="secondary-button card-action-btn" onClick={() => onOpenChat(device)}>
          <MessageSquare size={14} aria-hidden="true" />
          <span>对话</span>
        </button>
        {canOpenProbe && (
          <button
            type="button"
            className="secondary-button card-action-btn"
            onClick={() => onOpenProbe(device, null, 'latency')}
          >
            <Activity size={14} aria-hidden="true" />
            <span>{probe?.enabled ? '探针' : '开启探针'}</span>
          </button>
        )}
        <button type="button" className="secondary-button card-action-btn" onClick={() => onOpenDetail(device)}>
          <Info size={14} aria-hidden="true" />
          <span>详情</span>
        </button>
      </footer>
    </PinSpotlightCard>
  )
}
