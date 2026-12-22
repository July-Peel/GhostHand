import { api, devicesKey, FREE_CHAT_ID } from '../api'
import type { Command, Device } from '../api'
import { isDevMockEnabled } from '../mocks/probes'
import { getMockDevicesResponse } from '../mocks/devices'

export { devicesKey, FREE_CHAT_ID }
export type { Command, Device }

export async function fetchDevices(signal: AbortSignal): Promise<{
  devices: Device[]
  commands: Command[]
  free_chat: { enabled: boolean; model: string; task_state: Device['task_state'] }
}> {
  if (isDevMockEnabled()) {
    return getMockDevicesResponse()
  }
  return api.devices(signal)
}
