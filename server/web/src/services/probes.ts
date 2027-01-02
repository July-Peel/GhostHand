import { ApiError, post, request } from '../api'
import type { Device, DeviceProbeSummary } from '../api'
import { getMockDeviceProbe, getMockHostHistory, getMockTargetHistory, isDevMockEnabled, mutateMockProbe } from '../mocks/probes'

export type ProbeFamily = 'auto' | 'ipv4' | 'ipv6'
export type ProbeActualFamily = 'ipv4' | 'ipv6' | 'unknown'
export type TcpOutcome = 'ok' | 'timeout' | 'refused' | 'connect_error' | 'dns_error' | 'local_error'
export type ProbeWindowKey = '5m' | '1h' | '6h' | '24h' | '7d' | '30d'
export type HistoryStep = 'auto' | 'raw' | '1m' | '1h'

export type TcpWindowStats = {
  ok_n: number
  timeout_n: number
  refused_n: number
  connect_error_n: number
  dns_error_n: number
  local_error_n: number
  connection_n: number
  timeout_rate_pct: number | null
  failure_rate_pct: number | null
  success_rate_pct: number | null
  latest_outcome: TcpOutcome | null
  latest_at: number | null
  current_latency_us: number | null
  last_ok_at: number | null
  last_ok_latency_us: number | null
  min_latency_us: number | null
  avg_latency_us: number | null
  max_latency_us: number | null
  p95_latency_us: number | null
  jitter_us: number | null
  jitter_pair_n: number
  effective_interval_ms: number | null
}

export type CardBarPoint = {
  ts: number
  outcome: TcpOutcome
  latency_ms: number | null
}

export type ProbeTarget = {
  target_id: string
  preset_id?: string | null
  label: string
  host: string
  port: number
  family: ProbeFamily
  interval_ms: number
  timeout_ms: number
  color?: string
  sort_order?: number
  enabled: boolean
  retired_at: number | null
  effective_interval_ms: number | null
  apply_error_code: string | null
  stats_5m: TcpWindowStats
  sparkline_ms: (number | null)[]
  recent_bars?: CardBarPoint[]
}

export type ProbeTargetPreset = {
  preset_id: string
  label: string
  host: string
  port: number
  family: ProbeFamily
  interval_ms: number
  timeout_ms: number
  color: string
  sort_order: number
  bound_devices: number
  created_at: number
  updated_at: number
}

export type ProbeTargetPresetInput = {
  label: string
  host: string
  port: number
  family: ProbeFamily
  interval_ms: number
  timeout_ms: number
  color?: string
  sort_order?: number
}

export type DeviceTcpSeriesItem = {
  target_id: string
  preset_id?: string | null
  label: string
  endpoint: string
  color: string
  sort_order?: number
  enabled: boolean
  retired_at: number | null
  step: 'raw' | '1m' | '1h'
  step_ms?: number | null
  summary: TcpWindowStats
  points: TcpHistoryPoint[]
}

export type DeviceTcpSeries = {
  device_id: string
  from: number
  to: number
  series: DeviceTcpSeriesItem[]
}

export type HostSnapshot = {
  revision: number
  sample_no: number
  sampled_at: number
  received_at: number
  period_ms: number
  counter_epoch: string
  cpu_pct: number | null
  mem_used_bytes: string | null
  mem_total_bytes: string | null
  disk_used_bytes: string | null
  disk_total_bytes: string | null
  rx_total_bytes: string | null
  tx_total_bytes: string | null
  rx_bps: number | null
  tx_bps: number | null
  uptime_s: number | null
  today_rx_bytes?: string | null
  today_tx_bytes?: string | null
  month_rx_bytes?: string | null
  month_tx_bytes?: string | null
  traffic_total_rx_bytes?: string | null
  traffic_total_tx_bytes?: string | null
}

export type TrafficDay = {
  day: string
  rx_bytes: string
  tx_bytes: string
}

export type TrafficCalendar = {
  device_id: string
  month: string
  today: string
  month_rx_bytes: string
  month_tx_bytes: string
  today_rx_bytes: string
  today_tx_bytes: string
  total_rx_bytes: string
  total_tx_bytes: string
  earliest_month: string | null
  days: TrafficDay[]
}

export type DeviceProbeDetail = {
  device_id: string
  supported: boolean
  host_supported: boolean
  enabled: boolean
  host_enabled: boolean
  period_ms: number
  status: DeviceProbeSummary['status']
  reason: string | null
  revision: number
  applied_revision: number | null
  running: boolean
  host_running: boolean
  last_sample_at: number | null
  sync_stage: 'saved' | 'awaiting_apply' | 'awaiting_first_sample' | 'measuring' | 'stale' | 'disabled' | 'error'
  active_target_id?: string | null
  targets: ProbeTarget[]
  latest_host: HostSnapshot | null
}

export type TcpHistoryPoint = {
  ts: number
  ok_n: number
  timeout_n: number
  refused_n: number
  connect_error_n: number
  dns_error_n: number
  local_error_n: number
  connection_n: number
  avg_latency_us: number | null
  min_latency_us: number | null
  max_latency_us: number | null
  timeout_rate_pct: number | null
  failure_rate_pct: number | null
  outcome?: TcpOutcome | null
  family?: ProbeActualFamily
  effective_interval_ms?: number | null
}

export type TcpTargetHistory = {
  device_id: string
  target_id: string
  from: number
  to: number
  step: 'raw' | '1m' | '1h'
  step_ms?: number | null
  full_raw_window: boolean
  summary: TcpWindowStats
  points: TcpHistoryPoint[]
  next_cursor?: string | null
}

export type HostHistoryPoint = {
  ts: number
  cpu_pct: number | null
  mem_used_pct: number | null
  disk_used_pct: number | null
  rx_bps: number | null
  tx_bps: number | null
}

export type HostMetricsHistory = {
  device_id: string
  from: number
  to: number
  step: 'raw' | '1m' | '1h'
  points: HostHistoryPoint[]
}

export type ProbeTargetMutationInput = {
  expected_revision: number
  label: string
  host: string
  port: number
  family: ProbeFamily
  interval_ms: number
  timeout_ms: number
  enabled: boolean
}

export class ProbeServerUnsupportedError extends Error {
  constructor() {
    super('当前服务端版本未提供探针接口。')
  }
}

export const probePresetsKey = ['probe-presets'] as const
export const probeConfigKey = (deviceId: string) => ['probe-config', deviceId] as const
export const probeSeriesKey = (deviceId: string, window: ProbeWindowKey) =>
  ['probe-series', deviceId, window] as const
export const probeTargetHistoryKey = (
  deviceId: string,
  targetId: string,
  window: ProbeWindowKey,
) => ['probe-target-history', deviceId, targetId, window] as const
export const probeHostHistoryKey = (deviceId: string, window: ProbeWindowKey) =>
  ['probe-host-history', deviceId, window] as const
export const probeTrafficCalendarKey = (deviceId: string, month: string) =>
  ['probe-traffic-calendar', deviceId, month] as const

export const PROBE_WINDOW_MS: Record<ProbeWindowKey, number> = {
  '5m': 5 * 60 * 1000,
  '1h': 60 * 60 * 1000,
  '6h': 6 * 60 * 60 * 1000,
  '24h': 24 * 60 * 60 * 1000,
  '7d': 7 * 24 * 60 * 60 * 1000,
  '30d': 30 * 24 * 60 * 60 * 1000,
}

export const TCP_OUTCOME_LABELS: Record<TcpOutcome, string> = {
  ok: '正常',
  timeout: '连接超时',
  refused: '连接被拒',
  connect_error: '连接错误',
  dns_error: 'DNS 错误',
  local_error: '本地错误',
}

export function formatEndpoint(host: string, port: number): string {
  return host.includes(':') ? `[${host}]:${port}` : `${host}:${port}`
}

export function formatLatencyMs(us: number | null | undefined): string {
  if (us === null || us === undefined || !Number.isFinite(us)) return '—'
  const ms = us / 1000
  return ms >= 100 ? `${Math.round(ms)} ms` : `${ms.toFixed(1)} ms`
}

export function formatRatePct(pct: number | null | undefined, num?: number, denom?: number): string {
  if (pct === null || pct === undefined || !Number.isFinite(pct)) return '—'
  const rounded = Number.isInteger(pct) ? String(pct) : pct.toFixed(1)
  if (num !== undefined && denom !== undefined && denom > 0) {
    return `${rounded}%（${num}/${denom}）`
  }
  return `${rounded}%`
}

export function bpsToMBps(bps: number | null | undefined): number | null {
  if (bps === null || bps === undefined || !Number.isFinite(bps)) return null
  return bps / 8 / 1_000_000
}

/** Check whether the frontend should ever issue probe requests for this device (Stage 1 §4.2 & B02). */
export function isDeviceProbeEligibleClient(device: Device): { eligible: boolean; reason: string | null } {
  if (device.revoked) return { eligible: false, reason: '设备凭证已吊销' }
  if (device.is_demo) return { eligible: false, reason: '模拟设备不支持探针' }
  if (device.platform === 'chat') return { eligible: false, reason: '虚拟闲聊不支持探针' }
  if (device.ssh_managed) return { eligible: false, reason: 'SSH 接入不支持探针' }
  if (device.probe && !device.probe.supported) {
    return {
      eligible: false,
      reason: device.probe.reason === 'capability_unknown'
        ? '设备尚未上报探针能力，请升级 Core 后重试'
        : '当前版本 Core 暂不支持探针，请升级节点',
    }
  }
  return { eligible: true, reason: null }
}

/** Pick representative target for device card:
 * prefer latest-abnormal enabled target in user sort order, else first enabled target. */
export function selectRepresentativeTarget(targets: ProbeTarget[]): ProbeTarget | null {
  const active = targets.filter(t => t.enabled && t.retired_at === null)
  if (active.length === 0) return null
  const abnormal = active.find(t => t.stats_5m.latest_outcome !== null && t.stats_5m.latest_outcome !== 'ok')
  return abnormal ?? active[0]
}

const deviceProbeBase = (deviceId: string) => `/api/devices/${encodeURIComponent(deviceId)}/probe`

function wrapLegacyNotFound(err: unknown): never {
  if (err instanceof ApiError && (err.status === 404 || err.status === 405 || err.status === 501)) {
    throw new ProbeServerUnsupportedError()
  }
  throw err
}

export const probeService = {
  async listPresets(signal?: AbortSignal): Promise<ProbeTargetPreset[]> {
    try {
      const res = await request<{ presets: ProbeTargetPreset[] }>('/api/settings/probe-targets', { signal })
      return res.presets ?? []
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async createPreset(payload: ProbeTargetPresetInput, csrf: string): Promise<ProbeTargetPreset> {
    try {
      return await request<ProbeTargetPreset>('/api/settings/probe-targets', post(payload, csrf))
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async updatePreset(presetId: string, payload: ProbeTargetPresetInput, csrf: string): Promise<ProbeTargetPreset> {
    try {
      return await request<ProbeTargetPreset>(
        `/api/settings/probe-targets/${encodeURIComponent(presetId)}/update`,
        post(payload, csrf),
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async deletePreset(presetId: string, csrf: string): Promise<void> {
    try {
      await request<{ ok: boolean }>(
        `/api/settings/probe-targets/${encodeURIComponent(presetId)}/delete`,
        post({}, csrf),
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async syncBindings(
    deviceId: string,
    expectedRevision: number,
    presetIds: string[],
    csrf: string,
  ): Promise<DeviceProbeDetail> {
    try {
      return await request<DeviceProbeDetail>(
        `${deviceProbeBase(deviceId)}/bindings`,
        post({ expected_revision: expectedRevision, preset_ids: presetIds }, csrf),
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async getDeviceSeries(
    deviceId: string,
    window: ProbeWindowKey,
    step: HistoryStep = 'auto',
    signal?: AbortSignal,
  ): Promise<DeviceTcpSeries> {
    const to = Date.now()
    const from = to - PROBE_WINDOW_MS[window]
    if (isDevMockEnabled()) {
      const detail = getMockDeviceProbe(deviceId)
      const targets = detail?.targets.filter(t => t.retired_at === null) ?? []
      const palette = ['#38bdf8', '#fb923c', '#facc15', '#34d399', '#c084fc']
      return {
        device_id: deviceId,
        from,
        to,
        series: targets.map((t, idx) => {
          const hist = getMockTargetHistory(deviceId, t.target_id, from, to, window)
          return {
            target_id: t.target_id,
            preset_id: t.preset_id ?? null,
            label: t.label,
            endpoint: formatEndpoint(t.host, t.port),
            color: t.color || palette[idx % palette.length],
            enabled: t.enabled,
            retired_at: t.retired_at,
            step: hist.step,
            step_ms: hist.step_ms,
            summary: hist.summary,
            points: hist.points,
          }
        }),
      }
    }
    const qs = new URLSearchParams({ from: String(from), to: String(to), step })
    try {
      return await request<DeviceTcpSeries>(
        `${deviceProbeBase(deviceId)}/tcping/series?${qs.toString()}`,
        { signal },
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async getConfig(deviceId: string, signal?: AbortSignal): Promise<DeviceProbeDetail> {
    if (isDevMockEnabled()) {
      const mock = getMockDeviceProbe(deviceId)
      if (mock) return mock
    }
    try {
      return await request<DeviceProbeDetail>(deviceProbeBase(deviceId), { signal })
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async updateConfig(
    deviceId: string,
    payload: { expected_revision: number; enabled: boolean; host_enabled?: boolean; period_ms?: number },
    csrf: string,
  ): Promise<DeviceProbeDetail> {
    if (isDevMockEnabled()) {
      return mutateMockProbe(deviceId, { kind: 'config', ...payload })
    }
    try {
      return await request<DeviceProbeDetail>(deviceProbeBase(deviceId), post(payload, csrf))
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async createTarget(
    deviceId: string,
    payload: ProbeTargetMutationInput,
    csrf: string,
  ): Promise<DeviceProbeDetail> {
    if (isDevMockEnabled()) {
      return mutateMockProbe(deviceId, { kind: 'create_target', input: payload })
    }
    try {
      return await request<DeviceProbeDetail>(`${deviceProbeBase(deviceId)}/targets`, post(payload, csrf))
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async updateTarget(
    deviceId: string,
    targetId: string,
    payload: Partial<ProbeTargetMutationInput> & { expected_revision: number },
    csrf: string,
  ): Promise<DeviceProbeDetail> {
    if (isDevMockEnabled()) {
      return mutateMockProbe(deviceId, { kind: 'update_target', targetId, input: payload })
    }
    try {
      return await request<DeviceProbeDetail>(
        `${deviceProbeBase(deviceId)}/targets/${encodeURIComponent(targetId)}/update`,
        post(payload, csrf),
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async deleteTarget(
    deviceId: string,
    targetId: string,
    expectedRevision: number,
    csrf: string,
  ): Promise<DeviceProbeDetail> {
    if (isDevMockEnabled()) {
      return mutateMockProbe(deviceId, { kind: 'delete_target', targetId, expected_revision: expectedRevision })
    }
    try {
      return await request<DeviceProbeDetail>(
        `${deviceProbeBase(deviceId)}/targets/${encodeURIComponent(targetId)}/delete`,
        post({ expected_revision: expectedRevision }, csrf),
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async reorderTargets(
    deviceId: string,
    targetIds: string[],
    csrf: string,
  ): Promise<DeviceProbeDetail> {
    if (isDevMockEnabled()) {
      return mutateMockProbe(deviceId, { kind: 'reorder_targets', targetIds })
    }
    try {
      return await request<DeviceProbeDetail>(
        `${deviceProbeBase(deviceId)}/targets/reorder`,
        post({ target_ids: targetIds }, csrf),
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async getTargetHistory(
    deviceId: string,
    targetId: string,
    window: ProbeWindowKey,
    step: HistoryStep = 'auto',
    signal?: AbortSignal,
  ): Promise<TcpTargetHistory> {
    const to = Date.now()
    const from = to - PROBE_WINDOW_MS[window]
    if (isDevMockEnabled()) {
      return getMockTargetHistory(deviceId, targetId, from, to, window)
    }
    const qs = new URLSearchParams({ from: String(from), to: String(to), step })
    try {
      const load = () => request<TcpTargetHistory>(
        `${deviceProbeBase(deviceId)}/targets/${encodeURIComponent(targetId)}/history?${qs.toString()}`,
        { signal },
      )
      const history = await load()
      // Keep the entire selected interval when a raw page is truncated.
      if (step === 'auto' && history.next_cursor) {
        qs.set('step', '1m')
        return await load()
      }
      return history
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async getHostHistory(
    deviceId: string,
    window: ProbeWindowKey,
    step: HistoryStep = 'auto',
    signal?: AbortSignal,
  ): Promise<HostMetricsHistory> {
    const to = Date.now()
    const from = to - PROBE_WINDOW_MS[window]
    if (isDevMockEnabled()) {
      return getMockHostHistory(deviceId, from, to, window)
    }
    const qs = new URLSearchParams({ from: String(from), to: String(to), step })
    try {
      return await request<HostMetricsHistory>(
        `${deviceProbeBase(deviceId)}/history?${qs.toString()}`,
        { signal },
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },

  async getTrafficCalendar(
    deviceId: string,
    month?: string,
    signal?: AbortSignal,
  ): Promise<TrafficCalendar> {
    const qs = new URLSearchParams()
    if (month) qs.set('month', month)
    const suffix = qs.toString() ? `?${qs.toString()}` : ''
    try {
      return await request<TrafficCalendar>(
        `${deviceProbeBase(deviceId)}/traffic/calendar${suffix}`,
        { signal },
      )
    } catch (err) {
      wrapLegacyNotFound(err)
    }
  },
}
