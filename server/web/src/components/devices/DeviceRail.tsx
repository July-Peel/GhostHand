import { useMemo } from 'react'
import { Divider, Indicator, NavLink, ScrollArea, Stack, Text } from '@mantine/core'
import { Bot, LayoutGrid, Plus, Settings } from 'lucide-react'
import type { Device } from '../../api'
import { connectionColors } from '../../device-ui'
import { DeviceIdentity } from './DeviceIdentity'

function deviceRailPriority(device: Device): number {
  switch (device.conn_state) {
    case 'online': return 0
    case 'unstable': return 1
    case 'sleeping': return 2
    default: return 3
  }
}

export function DeviceRail({
  devices,
  activeDeviceId,
  isOverview,
  isFreeChat,
  isPairing,
  settingsActive,
  freeChatEnabled,
  onSelectOverview,
  onSelectFreeChat,
  onSelectDevice,
  onSelectPairing,
  onSelectSettings,
}: {
  devices: Device[]
  activeDeviceId: string | null
  isOverview: boolean
  isFreeChat: boolean
  isPairing: boolean
  settingsActive: boolean
  freeChatEnabled: boolean
  onSelectOverview: () => void
  onSelectFreeChat: () => void
  onSelectDevice: (device: Device) => void
  onSelectPairing: () => void
  onSelectSettings: () => void
}) {
  const sortedDevices = useMemo(
    () => [...devices].sort((a, b) => deviceRailPriority(a) - deviceRailPriority(b)),
    [devices],
  )

  return (
    <Stack h="100%" gap={0} p="xs">
      <Stack gap={2}>
        <NavLink
          label="设备总览"
          leftSection={<LayoutGrid size={16} />}
          active={isOverview}
          onClick={onSelectOverview}
          style={{ borderRadius: 'var(--mantine-radius-md)' }}
        />
        {freeChatEnabled && (
          <NavLink
            label="随意闲聊"
            leftSection={<Bot size={16} />}
            active={isFreeChat}
            onClick={onSelectFreeChat}
            style={{ borderRadius: 'var(--mantine-radius-md)' }}
          />
        )}
      </Stack>

      <Divider my="xs" label={<Text size="xs" c="dimmed">设备 ({devices.length})</Text>} labelPosition="left" />

      <ScrollArea flex={1} offsetScrollbars scrollbarSize={6}>
        <Stack gap={2}>
          {sortedDevices.map(device => {
            const active = activeDeviceId === device.id
            return (
              <NavLink
                key={device.id}
                label={device.name}
                description={device.os_version || device.arch}
                active={active}
                onClick={() => onSelectDevice(device)}
                style={{ borderRadius: 'var(--mantine-radius-md)' }}
                leftSection={
                  <Indicator
                    color={connectionColors[device.conn_state]}
                    size={8}
                    offset={2}
                    position="bottom-end"
                    withBorder
                  >
                    <DeviceIdentity device={device} compact />
                  </Indicator>
                }
              />
            )
          })}
        </Stack>
      </ScrollArea>

      <Divider my="xs" />

      <Stack gap={2}>
        <NavLink
          label="添加设备"
          leftSection={<Plus size={16} />}
          active={isPairing}
          onClick={onSelectPairing}
          style={{ borderRadius: 'var(--mantine-radius-md)' }}
        />
        <NavLink
          label="系统设置"
          leftSection={<Settings size={16} />}
          active={settingsActive}
          onClick={onSelectSettings}
          style={{ borderRadius: 'var(--mantine-radius-md)' }}
        />
      </Stack>
    </Stack>
  )
}
