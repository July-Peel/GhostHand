import { useEffect } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { devicesKey, messagesKey, sessionKey } from '../api'
import type { Device, DeviceProbeSummary } from '../api'
import { connectionKey, rdpKey, sshKey } from '../agent-api'
import { musicDownloadsKey } from './music'
import { isDeviceProbeEligibleClient, probeConfigKey } from './probes'
import { useProbeStore } from '../state/probeStore'
import type { ProbeHostDelta, ProbeLiveDelta } from '../state/probeStore'
import { isDevMockEnabled } from '../mocks/probes'
import { startMockProbeStream } from '../mocks/events'

/** Subscribe to core `/api/events` (devices, messages, audio sync, music.request). */
export function useCoreEvents(enabled: boolean) {
  const client = useQueryClient()

  useEffect(() => {
    if (!enabled || isDevMockEnabled()) return
    const stream = new EventSource('/api/events')
    const changedDevices = new Set<string>()
    let refreshAll = false
    let timer: ReturnType<typeof setTimeout> | undefined

    function scheduleRefresh() {
      if (timer !== undefined) return
      timer = setTimeout(() => {
        timer = undefined
        void client.invalidateQueries({ queryKey: devicesKey })
        void client.invalidateQueries({ queryKey: ['audio-devices'] })
        if (refreshAll) {
          refreshAudio()
          void client.invalidateQueries({ queryKey: ['probe-target-history'] })
          void client.invalidateQueries({ queryKey: ['probe-host-history'] })
          void client.invalidateQueries({ queryKey: ['messages'] })
          void client.invalidateQueries({ queryKey: ['connection'] })
          void client.invalidateQueries({ queryKey: ['rdp'] })
          void client.invalidateQueries({ queryKey: ['ssh'] })
          void client.invalidateQueries({ queryKey: ['probe-config'] })
        } else {
          for (const id of changedDevices) {
            void client.invalidateQueries({ queryKey: messagesKey(id) })
            void client.invalidateQueries({ queryKey: connectionKey(id) })
            void client.invalidateQueries({ queryKey: rdpKey(id) })
            void client.invalidateQueries({ queryKey: sshKey(id) })
            void client.invalidateQueries({ queryKey: probeConfigKey(id) })
          }
        }
        refreshAll = false
        changedDevices.clear()
      }, 60)
    }

    // Live audio notifications have no replay cursor.
    function refreshAudio() {
      window.dispatchEvent(new Event('ghosthand:audio-refresh'))
      for (const key of ['audio-sources', 'tts-config', 'music-downloads']) {
        void client.invalidateQueries({ queryKey: [key] })
      }
    }
    let reconnecting = false
    stream.onopen = () => {
      if (!reconnecting) return
      reconnecting = false
      void client.invalidateQueries({ queryKey: ['audio-devices'] })
      refreshAudio()
    }
    stream.addEventListener('music.source.verified', () => {
      void client.invalidateQueries({ queryKey: ['audio-sources'] })
    })
    stream.addEventListener('music.device.sync', () => {
      void client.invalidateQueries({ queryKey: ['audio-devices'] })
      void client.invalidateQueries({ queryKey: ['audio-sources'] })
    })
    stream.addEventListener('tts.device.sync', () => {
      void client.invalidateQueries({ queryKey: ['tts-config'] })
    })
    stream.onerror = () => {
      reconnecting = true
      void client.invalidateQueries({ queryKey: sessionKey })
    }
    stream.addEventListener('refresh', () => {
      refreshAll = true
      scheduleRefresh()
    })
    stream.addEventListener('device.changed', event => {
      if (!(event instanceof MessageEvent)) return
      try {
        const { device_id: id } = JSON.parse(event.data) as { device_id: string }
        if (id) {
          changedDevices.add(id)
          scheduleRefresh()
        }
      } catch {
        // Ignore malformed payloads.
      }
    })
    // 2.0 music.request event only invalidates targeted music downloads/requests, never messages (B04).
    stream.addEventListener('music.request', event => {
      if (!(event instanceof MessageEvent)) return
      try {
        const payload = JSON.parse(event.data) as {
          request_id?: string
          action?: string
          device_id?: string
          state?: string
          version?: number
        }
        if (payload.device_id && (!payload.action || payload.action === 'music.download' || payload.action.startsWith('download.'))) {
          void client.invalidateQueries({ queryKey: musicDownloadsKey(payload.device_id) })
        }
        // 派发浏览器内事件以立即唤醒正在等待该请求终态的音乐服务调用（M2 修复）。
        if (payload.request_id) {
          window.dispatchEvent(new CustomEvent('ghosthand:music-request', { detail: payload }))
        }
      } catch {
        // Ignore malformed payloads.
      }
    })

    return () => {
      stream.close()
      clearTimeout(timer)
    }
  }, [client, enabled])
}

/** Shared single `/api/probes/live` SSE connection (B04).
 * - Never opens per-card connections.
 * - Never triggers `messages` invalidations.
 * - Does not start when legacy server does not provide `device.probe` summaries.
 * - Closes automatically when leaving Overview / Probe pages or on logout/401. */
export function useProbeLiveStream(options: {
  active: boolean
  deviceId?: string
  devices: Device[]
}) {
  const client = useQueryClient()
  const { active, deviceId, devices } = options
  const hasServerProbe = devices.some(d => d.probe !== undefined)
  const devMock = isDevMockEnabled()
  const scopedDevice = deviceId ? devices.find(d => d.id === deviceId) : undefined
  const scopedEligible = !deviceId || (scopedDevice !== undefined && isDeviceProbeEligibleClient(scopedDevice).eligible)

  useEffect(() => {
    const store = useProbeStore.getState()
    if (!active || !scopedEligible) {
      store.setStreamStatus('idle')
      return
    }
    if (devMock) {
      store.setStreamStatus('live')
      const initial: Record<string, DeviceProbeSummary> = {}
      for (const d of devices) {
        if (d.probe && (!deviceId || d.id === deviceId)) initial[d.id] = d.probe
      }
      store.applySnapshot(initial, deviceId)
      return startMockProbeStream(delta => {
        if (!deviceId || delta.device_id === deviceId) {
          useProbeStore.getState().applyTcpDelta(delta)
        }
      })
    }
    // Legacy server without `probe` field: do not open `/api/probes/live` (Stage 2 B04).
    if (!hasServerProbe) {
      store.setStreamStatus('unsupported')
      return
    }

    const url = deviceId
      ? `/api/probes/live?device=${encodeURIComponent(deviceId)}`
      : '/api/probes/live'
    store.setStreamStatus('connecting')
    const stream = new EventSource(url)

    stream.onopen = () => {
      useProbeStore.getState().setStreamStatus('live')
    }
    stream.onerror = () => {
      void client.invalidateQueries({ queryKey: sessionKey })
      useProbeStore.getState().setStreamStatus('reconnecting')
    }
    stream.addEventListener('snapshot', event => {
      if (!(event instanceof MessageEvent)) return
      try {
        const data = JSON.parse(event.data) as { devices?: Record<string, DeviceProbeSummary> }
        if (data.devices) {
          useProbeStore.getState().applySnapshot(data.devices, deviceId)
          if (deviceId) {
            for (const key of ['probe-config', 'probe-target-history', 'probe-host-history']) {
              void client.invalidateQueries({ queryKey: [key, deviceId] })
            }
          }
        }
        useProbeStore.getState().setStreamStatus('live')
      } catch {
        // Ignore malformed snapshot.
      }
    })
    stream.addEventListener('probe.delta', event => {
      if (!(event instanceof MessageEvent)) return
      try {
        const payload = JSON.parse(event.data) as {
          kind?: 'tcp' | 'host'
          tcp?: ProbeLiveDelta
          host?: ProbeHostDelta
        } & Partial<ProbeLiveDelta>
        const id = payload.host?.device_id ?? payload.tcp?.device_id ?? payload.device_id
        if (!id || (deviceId && id !== deviceId)) return
        if (payload.kind === 'host' && payload.host) {
          useProbeStore.getState().applyHostDelta(payload.host)
        } else if (payload.tcp) {
          useProbeStore.getState().applyTcpDelta(payload.tcp)
        } else if (payload.device_id && payload.target_id && payload.sample_no) {
          useProbeStore.getState().applyTcpDelta(payload as ProbeLiveDelta)
        }
      } catch {
        // Ignore malformed delta.
      }
    })
    stream.addEventListener('probe.reset', event => {
      if (!(event instanceof MessageEvent)) return
      try {
        const { device_id: id } = JSON.parse(event.data) as { device_id?: string }
        if (id) useProbeStore.getState().resetDevice(id)
        else useProbeStore.getState().clearAll()
      } catch {
        // Ignore malformed reset.
      }
    })

    return () => {
      stream.close()
      useProbeStore.getState().setStreamStatus('idle')
    }
  }, [client, active, deviceId, devMock, hasServerProbe, scopedEligible])
}
