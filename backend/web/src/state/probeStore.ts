import { create } from 'zustand'
import type { DeviceProbeSummary } from '../api'
import type { HostSnapshot, ProbeActualFamily, TcpOutcome } from '../services/probes'

export type ProbeLiveDelta = {
  device_id: string
  target_id: string
  conn_gen: number
  revision: number
  sample_no: number
  sampled_at: number
  received_at: number
  outcome: TcpOutcome
  latency_us: number | null
  dns_us: number | null
  family: ProbeActualFamily
  effective_interval_ms: number
  summary?: DeviceProbeSummary
}

export type ProbeHostDelta = {
  device_id: string
  conn_gen: number
  sample: HostSnapshot
}

type DedupCursor = {
  conn_gen: number
  revision: number
  sample_no: number
}

type ProbeStoreState = {
  streamStatus: 'idle' | 'connecting' | 'live' | 'reconnecting' | 'unsupported'
  summaries: Record<string, DeviceProbeSummary>
  latestSamples: Record<string, ProbeLiveDelta>
  hostSnapshots: Record<string, HostSnapshot>
  tcpCursors: Record<string, DedupCursor>
  hostCursors: Record<string, { conn_gen: number; sample_no: number }>
  deltaVersion: number
  deviceDeltaVersion: Record<string, number>
  setStreamStatus: (status: ProbeStoreState['streamStatus']) => void
  applySnapshot: (entries: Record<string, DeviceProbeSummary>, scopedDeviceId?: string) => void
  applyTcpDelta: (delta: ProbeLiveDelta) => boolean
  applyHostDelta: (delta: ProbeHostDelta) => boolean
  resetDevice: (deviceId: string) => void
  clearAll: () => void
}

const sampleKey = (deviceId: string, targetId: string) => `${deviceId}::${targetId}`

export const useProbeStore = create<ProbeStoreState>((set, get) => ({
  streamStatus: 'idle',
  summaries: {},
  latestSamples: {},
  hostSnapshots: {},
  tcpCursors: {},
  hostCursors: {},
  deltaVersion: 0,
  deviceDeltaVersion: {},

  setStreamStatus: streamStatus => set({ streamStatus }),

  applySnapshot: (entries, scopedDeviceId) => set(state => {
    const merged: Record<string, DeviceProbeSummary> = scopedDeviceId
      ? { ...state.summaries }
      : {}
    // 单设备流快照若不再包含目标设备，清理其旧摘要；全局流快照自动裁剪已删除或已吊销设备（W1 修复）。
    if (scopedDeviceId && !(scopedDeviceId in entries)) {
      delete merged[scopedDeviceId]
    }
    for (const [deviceId, incoming] of Object.entries(entries)) {
      if (scopedDeviceId && deviceId !== scopedDeviceId) continue
      const existing = state.summaries[deviceId]
      // Old snapshot revision must never overwrite a newer configuration revision (Stage 2 B04).
      if (existing && incoming.revision < existing.revision) {
        merged[deviceId] = existing
        continue
      }
      merged[deviceId] = incoming
    }
    const latestSamples = { ...state.latestSamples }
    const tcpCursors = { ...state.tcpCursors }
    const hostSnapshots = { ...state.hostSnapshots }
    const hostCursors = { ...state.hostCursors }
    const stale = (id: string, revision: number) =>
      (!scopedDeviceId || scopedDeviceId === id) &&
      (!merged[id]?.enabled || merged[id].revision > revision)
    for (const [key, sample] of Object.entries(latestSamples)) {
      if (!stale(sample.device_id, sample.revision)) continue
      delete latestSamples[key]
      delete tcpCursors[key]
    }
    for (const [id, sample] of Object.entries(hostSnapshots)) {
      if (!stale(id, sample.revision)) continue
      delete hostSnapshots[id]
      delete hostCursors[id]
    }
    return {
      latestSamples, tcpCursors, hostSnapshots, hostCursors,
      summaries: merged,
      deltaVersion: state.deltaVersion + 1,
    }
  }),

  applyTcpDelta: delta => {
    const key = sampleKey(delta.device_id, delta.target_id)
    const state = get()
    const configuration = state.summaries[delta.device_id]
    if (configuration && (delta.revision < configuration.revision ||
      (delta.revision === configuration.revision && !configuration.enabled))) return false
    const prev = state.tcpCursors[key]
    if (prev) {
      // Connection generation takes strict priority; within same gen, dedupe by revision & sample_no.
      if (delta.conn_gen < prev.conn_gen) return false
      if (delta.conn_gen === prev.conn_gen) {
        if (delta.revision < prev.revision) return false
        if (delta.revision === prev.revision && delta.sample_no <= prev.sample_no) return false
      }
    }
    const existingSummary = state.summaries[delta.device_id]
    const nextSummary = delta.summary && (!existingSummary || delta.summary.revision >= existingSummary.revision)
      ? delta.summary
      : existingSummary

    set({
      tcpCursors: {
        ...state.tcpCursors,
        [key]: { conn_gen: delta.conn_gen, revision: delta.revision, sample_no: delta.sample_no },
      },
      latestSamples: {
        ...state.latestSamples,
        [key]: delta,
      },
      ...(nextSummary ? { summaries: { ...state.summaries, [delta.device_id]: nextSummary } } : {}),
      deltaVersion: state.deltaVersion + 1,
      deviceDeltaVersion: {
        ...state.deviceDeltaVersion,
        [delta.device_id]: (state.deviceDeltaVersion[delta.device_id] ?? 0) + 1,
      },
    })
    return true
  },

  applyHostDelta: delta => {
    const state = get()
    const configuration = state.summaries[delta.device_id]
    if (configuration && (delta.sample.revision < configuration.revision ||
      (delta.sample.revision === configuration.revision && !configuration.enabled))) return false
    const prev = state.hostCursors[delta.device_id]
    if (prev) {
      if (delta.conn_gen < prev.conn_gen) return false
      if (delta.conn_gen === prev.conn_gen && delta.sample.sample_no <= prev.sample_no) return false
    }
    set({
      hostCursors: {
        ...state.hostCursors,
        [delta.device_id]: { conn_gen: delta.conn_gen, sample_no: delta.sample.sample_no },
      },
      hostSnapshots: {
        ...state.hostSnapshots,
        [delta.device_id]: delta.sample,
      },
      deltaVersion: state.deltaVersion + 1,
      deviceDeltaVersion: {
        ...state.deviceDeltaVersion,
        [delta.device_id]: (state.deviceDeltaVersion[delta.device_id] ?? 0) + 1,
      },
    })
    return true
  },

  resetDevice: deviceId => set(state => {
    const summaries = { ...state.summaries }
    delete summaries[deviceId]
    const hostSnapshots = { ...state.hostSnapshots }
    delete hostSnapshots[deviceId]
    const hostCursors = { ...state.hostCursors }
    delete hostCursors[deviceId]
    const prefix = `${deviceId}::`
    const latestSamples = Object.fromEntries(
      Object.entries(state.latestSamples).filter(([k]) => !k.startsWith(prefix)),
    )
    const tcpCursors = Object.fromEntries(
      Object.entries(state.tcpCursors).filter(([k]) => !k.startsWith(prefix)),
    )
    return {
      summaries,
      hostSnapshots,
      hostCursors,
      latestSamples,
      tcpCursors,
      deltaVersion: state.deltaVersion + 1,
      deviceDeltaVersion: {
        ...state.deviceDeltaVersion,
        [deviceId]: (state.deviceDeltaVersion[deviceId] ?? 0) + 1,
      },
    }
  }),

  clearAll: () => set({
    streamStatus: 'idle',
    summaries: {},
    latestSamples: {},
    hostSnapshots: {},
    tcpCursors: {},
    hostCursors: {},
    deltaVersion: 0,
    deviceDeltaVersion: {},
  }),
}))
