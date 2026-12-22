import { Activity, AlertTriangle, Info, MessageSquare } from 'lucide-react'
import type { Device, DeviceProbeSummary } from '../../api'
import { PinSpotlightCard } from '../pin-ui/PinSpotlightCard'
import { DeviceIdentity } from './DeviceIdentity'
import { StatusLine } from './StatusLine'
import { formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'
import { useProbeStore } from '../../state/probeStore'

const shortTime = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })

function MiniSparkline({ values, tone }: { values: (number | null)[]; tone: 'ok' | 'warn' | 'danger' }) {
  const valid = values.filter((v): v is number => v !== null && Number.isFinite(v))
  if (valid.length < 2) return null
  const min = Math.min(...valid)
  const max = Math.max(...valid)
  const range = Math.max(1, max - min)
  const width = 120
  const height = 28
  const stepX = width / Math.max(1, values.length - 1)

  const segments: string[] = []
  let current: string[] = []
  values.forEach((v, idx) => {
    if (v === null) {
      if (current.length > 0) {
        segments.push(current.join(' '))
        current = []
      }
      return
    }
    const x = (idx * stepX).toFixed(1)
    const y = (height - 4 - ((v - min) / range) * (height - 8)).toFixed(1)
    current.push(`${current.length === 0 ? 'M' : 'L'}${x},${y}`)
  })
  if (current.length > 0) segments.push(current.join(' '))

  return (
    <svg className={`card-sparkline tone-${tone}`} viewBox={`0 0 ${width} ${height}`} width={width} height={height} aria-hidden="true">
      {segments.map((d, i) => (
        <path key={i} d={d} fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
      ))}
    </svg>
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
  onOpenProbe: (device: Device, targetId?: string | null) => void
}) {
  const liveSummary = useProbeStore(state => state.summaries[device.id])
  const probe: DeviceProbeSummary | undefined = liveSummary ?? device.probe
  const tcp = probe?.tcp_summary ?? null

  const isSSH = Boolean(device.ssh_managed)
  const subtitle = [showGroup && (device.group || '未分组'), device.os_version || device.arch].filter(Boolean).join(' · ')
  const isLegacyServer = probe === undefined
  const isLegacyAgent = !isSSH && !isLegacyServer && !probe.supported
  const canOpenProbe = !isSSH && !device.is_demo && !device.revoked && !isLegacyAgent

  const isStale = probe?.status === 'stale'
  const isAbnormal = tcp !== null && tcp.latest_outcome !== null && tcp.latest_outcome !== 'ok'
  const sparkTone: 'ok' | 'warn' | 'danger' = isAbnormal ? 'danger' : isStale ? 'warn' : 'ok'

  return (
    <PinSpotlightCard
      className={'device-card' + (device.revoked ? ' is-revoked' : '')}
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
            <button type="button" className="text-button" onClick={() => onOpenProbe(device)}>
              配置目标
            </button>
          </div>
        ) : probe.status === 'pending' && probe.reason === 'no_targets' ? (
          <div className="card-probe-disabled">
            <span>尚未配置监测目标</span>
            <button type="button" className="text-button" onClick={() => onOpenProbe(device)}>
              添加目标
            </button>
          </div>
        ) : tcp && tcp.representative_target_id ? (
          <button
            type="button"
            className={'card-probe-summary' + (isAbnormal ? ' is-abnormal' : '') + (isStale ? ' is-stale' : '')}
            onClick={() => onOpenProbe(device, tcp.representative_target_id)}
          >
            <div className="card-probe-target-row">
              <strong className="card-probe-target-name">
                {tcp.representative_label || tcp.representative_endpoint}
              </strong>
              {tcp.abnormal_target_count > 0 && (
                <span className="card-probe-alert-badge">
                  <AlertTriangle size={12} aria-hidden="true" />
                  {tcp.abnormal_target_count} 条异常
                </span>
              )}
            </div>
            <div className="card-probe-metrics-row">
              <div className="card-probe-metric-main">
                {isStale ? (
                  <span className="probe-badge stale">数据已过期</span>
                ) : tcp.latest_outcome && tcp.latest_outcome !== 'ok' ? (
                  <span className="probe-badge danger">{TCP_OUTCOME_LABELS[tcp.latest_outcome]}</span>
                ) : (
                  <span className="probe-latency-value">{formatLatencyMs(tcp.current_latency_us)}</span>
                )}
                <span className="probe-sub-metric">
                  5分超时率 {formatRatePct(tcp.timeout_rate_pct, tcp.timeout_n, tcp.connection_n)}
                  {tcp.failure_rate_pct !== null &&
                    tcp.failure_rate_pct !== undefined &&
                    tcp.failure_rate_pct !== tcp.timeout_rate_pct && (
                      <> · 失败率 {formatRatePct(tcp.failure_rate_pct)}</>
                    )}
                </span>
              </div>
              {!isStale && <MiniSparkline values={tcp.sparkline_ms} tone={sparkTone} />}
            </div>
            {isStale && probe.last_sample_at && (
              <p className="card-probe-stale-time">最后采样 {shortTime.format(probe.last_sample_at)}</p>
            )}
            {!isStale && tcp.latest_outcome && tcp.latest_outcome !== 'ok' && tcp.last_ok_latency_us !== null && (
              <p className="card-probe-stale-time">
                最近成功 {formatLatencyMs(tcp.last_ok_latency_us)}
              </p>
            )}
          </button>
        ) : (
          <p className="card-probe-muted">探针已开启，等待首个结果…</p>
        )}
      </div>

      <footer className="device-card-actions">
        <button type="button" className="secondary-button card-action-btn" onClick={() => onOpenChat(device)}>
          <MessageSquare size={14} aria-hidden="true" />
          <span>对话</span>
        </button>
        {canOpenProbe && (
          <button type="button" className="secondary-button card-action-btn" onClick={() => onOpenProbe(device)}>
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
