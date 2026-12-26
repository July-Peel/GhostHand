import { api, devicesKey, FREE_CHAT_ID } from '../api'
import type { Command, Device, DevicesResponse } from '../api'
import { isDevMockEnabled } from '../mocks/probes'
import { getMockDevicesResponse, reorderMockDevices } from '../mocks/devices'

export { devicesKey, FREE_CHAT_ID }
export type { Command, Device, DevicesResponse }

export async function fetchDevices(signal: AbortSignal): Promise<DevicesResponse> {
  if (isDevMockEnabled()) {
    return getMockDevicesResponse()
  }
  return api.devices(signal)
}

export async function reorderDevices(deviceIds: string[], csrf: string): Promise<void> {
  if (isDevMockEnabled()) {
    reorderMockDevices(deviceIds)
    return
  }
  await api.reorderDevices(deviceIds, csrf)
}
