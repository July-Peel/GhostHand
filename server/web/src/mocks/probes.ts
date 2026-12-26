import { ApiError } from '../api'
import type {
  DeviceProbeDetail,
  HostMetricsHistory,
  ProbeTarget,
  ProbeTargetMutationInput,
  ProbeWindowKey,
  TcpHistoryPoint,
  TcpTargetHistory,
} from '../services/probes'

const MOCK_FLAG_KEY = 'ghosthand-dev-mock'

/** Mock fixtures are strictly gated behind import.meta.env.DEV (Stage 2 B04). */
export function isDevMockEnabled(): boolean {
  if (!import.meta.env.DEV) return false
  try {
    return localStorage.getItem(MOCK_FLAG_KEY) === '1'
  } catch {
    return false
  }
}

export function setDevMockEnabled(enabled: boolean): void {
  if (!import.meta.env.DEV) return
  try {
    if (enabled) localStorage.setItem(MOCK_FLAG_KEY, '1')
    else localStorage.removeItem(MOCK_FLAG_KEY)
  } catch {
    // Ignore storage errors.
  }
}

function buildInitialMocks(): Map<string, DeviceProbeDetail> {
  const ts = Date.now()
  const map = new Map<string, DeviceProbeDetail>()

  // Exact Stage 1 §4.4 fixed worked example on `t_fixed_example`:
  // ok 20ms, ok 40ms, timeout, refused, dns_error -> N=4, timeout 25%, failure 50%, avg 30ms, p95 40ms, jitter 20ms, latest=dns_error, last_ok=40ms.
  map.set('dev_win_office', {
    device_id: 'dev_win_office',
    supported: true,
    host_supported: true,
    enabled: true,
    host_enabled: true,
    period_ms: 5000,
    status: 'running',
    reason: null,
    revision: 7,
    applied_revision: 7,
    running: true,
    host_running: true,
    last_sample_at: ts - 4000,
    sync_stage: 'measuring',
    targets: [
      {
        target_id: 't_fixed_example',
        label: '标准校验目标',
        host: 'service.example',
        port: 443,
        family: 'ipv4',
        interval_ms: 15000,
        timeout_ms: 2000,
        enabled: true,
        retired_at: null,
        effective_interval_ms: 15000,
        apply_error_code: null,
        stats_5m: {
          ok_n: 2,
          timeout_n: 1,
          refused_n: 1,
          connect_error_n: 0,
          dns_error_n: 1,
          local_error_n: 0,
          connection_n: 4,
          timeout_rate_pct: 25,
          failure_rate_pct: 50,
          success_rate_pct: 50,
          latest_outcome: 'dns_error',
          latest_at: ts - 4000,
          current_latency_us: null,
          last_ok_at: ts - 49000,
          last_ok_latency_us: 40000,
          min_latency_us: 20000,
          avg_latency_us: 30000,
          max_latency_us: 40000,
          p95_latency_us: 40000,
          jitter_us: 20000,
          jitter_pair_n: 1,
          effective_interval_ms: 15000,
        },
        sparkline_ms: [20, 40, null, null, null],
      },
      {
        target_id: 't_win_gateway',
        label: '内网网关',
        host: '192.168.10.1',
        port: 8443,
        family: 'ipv4',
        interval_ms: 15000,
        timeout_ms: 2000,
        enabled: true,
        retired_at: null,
        effective_interval_ms: 15000,
        apply_error_code: null,
        stats_5m: {
          ok_n: 18,
          timeout_n: 0,
          refused_n: 0,
          connect_error_n: 0,
          dns_error_n: 0,
          local_error_n: 0,
          connection_n: 18,
          timeout_rate_pct: 0,
          failure_rate_pct: 0,
          success_rate_pct: 100,
          latest_outcome: 'ok',
          latest_at: ts - 3000,
          current_latency_us: 3400,
          last_ok_at: ts - 3000,
          last_ok_latency_us: 3400,
          min_latency_us: 2800,
          avg_latency_us: 3500,
          max_latency_us: 5100,
          p95_latency_us: 4900,
          jitter_us: 600,
          jitter_pair_n: 17,
          effective_interval_ms: 15000,
        },
        sparkline_ms: [3.1, 3.3, 3.8, 3.2, 3.5, 4.0, 3.4],
      },
    ],
    latest_host: {
      revision: 7,
      sample_no: 42,
      sampled_at: ts - 4000,
      received_at: ts - 3900,
      period_ms: 5000,
      counter_epoch: 'boot-a/netset-2',
      cpu_pct: 24.7,
      mem_used_bytes: '2147483648',
      mem_total_bytes: '8589934592',
      disk_used_bytes: '32000000000',
      disk_total_bytes: '128000000000',
      rx_total_bytes: '8032000',
      tx_total_bytes: '470100',
      rx_bps: 80000,
      tx_bps: 16000,
      uptime_s: 5017,
    },
  })

  map.set('dev_linux_edge', {
    device_id: 'dev_linux_edge',
    supported: true,
    host_supported: true,
    enabled: true,
    host_enabled: false,
    period_ms: 15000,
    status: 'running',
    reason: null,
    revision: 3,
    applied_revision: 3,
    running: true,
    host_running: false,
    last_sample_at: ts - 5000,
    sync_stage: 'measuring',
    targets: [
      {
        target_id: 't_api_edge',
        label: '业务接口',
        host: 'api.service.example',
        port: 443,
        family: 'auto',
        interval_ms: 15000,
        timeout_ms: 2000,
        enabled: true,
        retired_at: null,
        effective_interval_ms: 15000,
        apply_error_code: null,
        stats_5m: {
          ok_n: 20,
          timeout_n: 0,
          refused_n: 0,
          connect_error_n: 0,
          dns_error_n: 0,
          local_error_n: 0,
          connection_n: 20,
          timeout_rate_pct: 0,
          failure_rate_pct: 0,
          success_rate_pct: 100,
          latest_outcome: 'ok',
          latest_at: ts - 5000,
          current_latency_us: 23400,
          last_ok_at: ts - 5000,
          last_ok_latency_us: 23400,
          min_latency_us: 21000,
          avg_latency_us: 23200,
          max_latency_us: 26800,
          p95_latency_us: 26100,
          jitter_us: 1400,
          jitter_pair_n: 19,
          effective_interval_ms: 15000,
        },
        sparkline_ms: [21.2, 22.8, 24.1, 22.9, 23.4, 25.0, 23.1, 22.6, 23.4],
      },
    ],
    latest_host: null,
  })

  map.set('dev_android_pixel', {
    device_id: 'dev_android_pixel',
    supported: true,
    host_supported: false,
    enabled: true,
    host_enabled: false,
    period_ms: 15000,
    status: 'stale',
    reason: 'stale_data',
    revision: 2,
    applied_revision: 2,
    running: true,
    host_running: false,
    last_sample_at: ts - 240000,
    sync_stage: 'stale',
    targets: [
      {
        target_id: 't_mobile_gw',
        label: '移动网关',
        host: 'gw.service.example',
        port: 443,
        family: 'ipv6',
        interval_ms: 15000,
        timeout_ms: 2000,
        enabled: true,
        retired_at: null,
        effective_interval_ms: 180000,
        apply_error_code: null,
        stats_5m: {
          ok_n: 6,
          timeout_n: 0,
          refused_n: 0,
          connect_error_n: 0,
          dns_error_n: 0,
          local_error_n: 0,
          connection_n: 6,
          timeout_rate_pct: 0,
          failure_rate_pct: 0,
          success_rate_pct: 100,
          latest_outcome: 'ok',
          latest_at: ts - 240000,
          current_latency_us: 46200,
          last_ok_at: ts - 240000,
          last_ok_latency_us: 46200,
          min_latency_us: 42000,
          avg_latency_us: 45300,
          max_latency_us: 49000,
          p95_latency_us: 49000,
          jitter_us: 3200,
          jitter_pair_n: 3,
          effective_interval_ms: 180000,
        },
        sparkline_ms: [42, 49, 44, null, null, 46.2],
      },
    ],
    latest_host: null,
  })

  return map
}

let mockStore: Map<string, DeviceProbeDetail> | null = null

function ensureStore(): Map<string, DeviceProbeDetail> {
  if (!mockStore) mockStore = buildInitialMocks()
  return mockStore
}

export function getMockDeviceProbe(deviceId: string): DeviceProbeDetail | null {
  const item = ensureStore().get(deviceId)
  return item ? structuredClone(item) : null
}

type MockMutation =
  | { kind: 'config'; expected_revision: number; enabled: boolean; host_enabled?: boolean; period_ms?: number }
  | { kind: 'create_target'; input: ProbeTargetMutationInput }
  | { kind: 'update_target'; targetId: string; input: Partial<ProbeTargetMutationInput> & { expected_revision: number } }
  | { kind: 'delete_target'; targetId: string; expected_revision: number }
  | { kind: 'reorder_targets'; targetIds: string[] }

export function mutateMockProbe(deviceId: string, action: MockMutation): DeviceProbeDetail {
  const store = ensureStore()
  const existing = store.get(deviceId)
  if (!existing) throw new ApiError(404, '设备不支持或未找到探针配置。')

  if (action.kind === 'reorder_targets') {
    const next = structuredClone(existing)
    const byId = new Map(next.targets.map(t => [t.target_id, t]))
    const ordered: ProbeTarget[] = []
    const seen = new Set<string>()
    for (const id of action.targetIds) {
      const found = byId.get(id)
      if (found && !seen.has(id)) {
        seen.add(id)
        ordered.push(found)
      }
    }
    for (const t of next.targets) {
      if (!seen.has(t.target_id)) ordered.push(t)
    }
    next.targets = ordered.map((t, idx) => ({ ...t, sort_order: idx }))
    store.set(deviceId, next)
    return structuredClone(next)
  }

  const expected = action.kind === 'create_target' || action.kind === 'update_target'
    ? action.input.expected_revision
    : action.expected_revision
  if (expected !== existing.revision) {
    throw new ApiError(409, '配置版本已更新，请刷新后核对再提交。')
  }

  const next = structuredClone(existing)
  next.revision += 1
  next.applied_revision = next.revision

  if (action.kind === 'config') {
    next.enabled = action.enabled
    if (action.host_enabled !== undefined) next.host_enabled = action.host_enabled
    if (action.period_ms !== undefined) next.period_ms = action.period_ms
  } else if (action.kind === 'create_target') {
    const t: ProbeTarget = {
      target_id: `t_${Math.random().toString(36).slice(2, 8)}`,
      label: action.input.label.trim(),
      host: action.input.host.trim().toLowerCase(),
      port: action.input.port,
      family: action.input.family,
      interval_ms: action.input.interval_ms,
      timeout_ms: action.input.timeout_ms,
      enabled: action.input.enabled,
      retired_at: null,
      effective_interval_ms: action.input.interval_ms,
      apply_error_code: null,
      stats_5m: {
        ok_n: 0, timeout_n: 0, refused_n: 0, connect_error_n: 0, dns_error_n: 0, local_error_n: 0,
        connection_n: 0, timeout_rate_pct: null, failure_rate_pct: null, success_rate_pct: null,
        latest_outcome: null, latest_at: null, current_latency_us: null, last_ok_at: null,
        last_ok_latency_us: null, min_latency_us: null, avg_latency_us: null, max_latency_us: null,
        p95_latency_us: null, jitter_us: null, jitter_pair_n: 0, effective_interval_ms: action.input.interval_ms,
      },
      sparkline_ms: [],
    }
    next.targets.push(t)
  } else if (action.kind === 'update_target') {
    const idx = next.targets.findIndex(t => t.target_id === action.targetId)
    if (idx < 0) throw new ApiError(404, '目标不存在。')
    const cur = next.targets[idx]
    const needsRetire = (action.input.host !== undefined && action.input.host !== cur.host) ||
      (action.input.port !== undefined && action.input.port !== cur.port) ||
      (action.input.family !== undefined && action.input.family !== cur.family) ||
      (action.input.timeout_ms !== undefined && action.input.timeout_ms !== cur.timeout_ms)
    if (needsRetire) {
      next.targets.splice(idx, 1, {
        ...structuredClone(cur),
        target_id: `t_${Math.random().toString(36).slice(2, 8)}`,
        label: action.input.label ?? cur.label,
        host: action.input.host ?? cur.host,
        port: action.input.port ?? cur.port,
        family: action.input.family ?? cur.family,
        interval_ms: action.input.interval_ms ?? cur.interval_ms,
        timeout_ms: action.input.timeout_ms ?? cur.timeout_ms,
        enabled: action.input.enabled ?? true,
        retired_at: null,
        sparkline_ms: [],
      })
    } else {
      next.targets[idx] = {
        ...cur,
        label: action.input.label ?? cur.label,
        interval_ms: action.input.interval_ms ?? cur.interval_ms,
        enabled: action.input.enabled ?? cur.enabled,
      }
    }
  } else if (action.kind === 'delete_target') {
    const idx = next.targets.findIndex(t => t.target_id === action.targetId)
    if (idx < 0) throw new ApiError(404, '目标不存在。')
    next.targets.splice(idx, 1)
  }

  const hasActiveTargets = next.targets.some(t => t.enabled && t.retired_at === null)
  if (!next.enabled) {
    next.status = 'disabled'
    next.sync_stage = 'disabled'
    next.running = false
    next.reason = null
  } else if (!hasActiveTargets && !next.host_enabled) {
    next.status = 'pending'
    next.sync_stage = 'awaiting_first_sample'
    next.running = false
    next.reason = 'no_targets'
  } else {
    next.status = 'running'
    next.sync_stage = 'measuring'
    next.running = true
    next.reason = null
  }

  store.set(deviceId, next)
  return structuredClone(next)
}

export function getMockTargetHistory(
  deviceId: string,
  targetId: string,
  from: number,
  to: number,
  window: ProbeWindowKey,
): TcpTargetHistory {
  const detail = ensureStore().get(deviceId)
  const target = detail?.targets.find(t => t.target_id === targetId)

  // Return exact Stage 1 §4.4 worked example points for `t_fixed_example` in 5m window!
  if (targetId === 't_fixed_example' && window === '5m' && target) {
    const base = to - 90_000
    const points: TcpHistoryPoint[] = [
      { ts: base, ok_n: 1, timeout_n: 0, refused_n: 0, connect_error_n: 0, dns_error_n: 0, local_error_n: 0, connection_n: 1, avg_latency_us: 20000, min_latency_us: 20000, max_latency_us: 20000, timeout_rate_pct: 0, failure_rate_pct: 0, outcome: 'ok', family: 'ipv4', effective_interval_ms: 15000 },
      { ts: base + 15000, ok_n: 1, timeout_n: 0, refused_n: 0, connect_error_n: 0, dns_error_n: 0, local_error_n: 0, connection_n: 1, avg_latency_us: 40000, min_latency_us: 40000, max_latency_us: 40000, timeout_rate_pct: 0, failure_rate_pct: 0, outcome: 'ok', family: 'ipv4', effective_interval_ms: 15000 },
      { ts: base + 30000, ok_n: 0, timeout_n: 1, refused_n: 0, connect_error_n: 0, dns_error_n: 0, local_error_n: 0, connection_n: 1, avg_latency_us: null, min_latency_us: null, max_latency_us: null, timeout_rate_pct: 100, failure_rate_pct: 100, outcome: 'timeout', family: 'ipv4', effective_interval_ms: 15000 },
      { ts: base + 45000, ok_n: 0, timeout_n: 0, refused_n: 1, connect_error_n: 0, dns_error_n: 0, local_error_n: 0, connection_n: 1, avg_latency_us: null, min_latency_us: null, max_latency_us: null, timeout_rate_pct: 0, failure_rate_pct: 100, outcome: 'refused', family: 'ipv4', effective_interval_ms: 15000 },
      { ts: base + 60000, ok_n: 0, timeout_n: 0, refused_n: 0, connect_error_n: 0, dns_error_n: 1, local_error_n: 0, connection_n: 0, avg_latency_us: null, min_latency_us: null, max_latency_us: null, timeout_rate_pct: null, failure_rate_pct: null, outcome: 'dns_error', family: 'unknown', effective_interval_ms: 15000 },
    ]
    return {
      device_id: deviceId,
      target_id: targetId,
      from,
      to,
      step: 'raw',
      full_raw_window: true,
      summary: target.stats_5m,
      points,
    }
  }

  const step = window === '5m' ? 'raw' : window === '1h' || window === '6h' || window === '24h' ? '1m' : '1h'
  const count = 24
  const span = Math.max(1000, to - from)
  const points: TcpHistoryPoint[] = []
  const baseLat = target?.stats_5m.avg_latency_us ?? 24000
  for (let i = 0; i < count; i++) {
    const ts = Math.round(from + (span * i) / (count - 1))
    // Leave an intentional gap at index 10 to verify blank-gap rendering.
    if (i === 10) {
      points.push({
        ts, ok_n: 0, timeout_n: 0, refused_n: 0, connect_error_n: 0, dns_error_n: 0, local_error_n: 0,
        connection_n: 0, avg_latency_us: null, min_latency_us: null, max_latency_us: null,
        timeout_rate_pct: null, failure_rate_pct: null, outcome: null,
      })
      continue
    }
    const isTimeout = i === 15
    const lat = Math.round(baseLat + Math.sin(i * 0.7) * 3500)
    points.push({
      ts,
      ok_n: isTimeout ? 0 : 4,
      timeout_n: isTimeout ? 1 : 0,
      refused_n: 0,
      connect_error_n: 0,
      dns_error_n: 0,
      local_error_n: 0,
      connection_n: isTimeout ? 1 : 4,
      avg_latency_us: isTimeout ? null : lat,
      min_latency_us: isTimeout ? null : Math.max(500, lat - 2000),
      max_latency_us: isTimeout ? null : lat + 3000,
      timeout_rate_pct: isTimeout ? 100 : 0,
      failure_rate_pct: isTimeout ? 100 : 0,
      outcome: isTimeout ? 'timeout' : 'ok',
      family: 'ipv4',
      effective_interval_ms: target?.effective_interval_ms ?? 15000,
    })
  }
  return {
    device_id: deviceId,
    target_id: targetId,
    from,
    to,
    step,
    full_raw_window: step === 'raw',
    summary: target?.stats_5m ?? {
      ok_n: 0, timeout_n: 0, refused_n: 0, connect_error_n: 0, dns_error_n: 0, local_error_n: 0,
      connection_n: 0, timeout_rate_pct: null, failure_rate_pct: null, success_rate_pct: null,
      latest_outcome: null, latest_at: null, current_latency_us: null, last_ok_at: null,
      last_ok_latency_us: null, min_latency_us: null, avg_latency_us: null, max_latency_us: null,
      p95_latency_us: null, jitter_us: null, jitter_pair_n: 0, effective_interval_ms: null,
    },
    points,
  }
}

export function getMockHostHistory(
  deviceId: string,
  from: number,
  to: number,
  window: ProbeWindowKey,
): HostMetricsHistory {
  const step = window === '5m' ? 'raw' : window === '1h' || window === '6h' || window === '24h' ? '1m' : '1h'
  const count = 24
  const span = Math.max(1000, to - from)
  const points = Array.from({ length: count }, (_, i) => ({
    ts: Math.round(from + (span * i) / (count - 1)),
    cpu_pct: i === 12 ? null : Number((22 + Math.sin(i * 0.5) * 9).toFixed(1)),
    mem_used_pct: i === 12 ? null : Number((44 + Math.cos(i * 0.3) * 3).toFixed(1)),
    disk_used_pct: 25.0,
    rx_bps: i === 12 ? null : Math.round(6_400_000 + Math.sin(i * 0.6) * 2_000_000),
    tx_bps: i === 12 ? null : Math.round(1_200_000 + Math.cos(i * 0.4) * 400_000),
  }))
  return { device_id: deviceId, from, to, step, points }
}
