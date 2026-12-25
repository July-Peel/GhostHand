import { Badge, Group, Loader, Text } from '@mantine/core'
import { BatteryCharging } from 'lucide-react'
import type { Device } from '../../api'
import { connectionColors, connections, desktops } from '../../device-ui'

export function StatusLine({ device }: { device: Device }) {
  const platformTag = device.ssh_managed
    ? 'SSH'
    : device.platform === 'windows'
      ? 'Windows'
      : device.platform === 'android'
        ? 'Android'
        : device.platform === 'linux'
          ? 'Linux'
          : '对话'

  return (
    <Group gap={6} wrap="wrap">
      <Badge size="xs" variant="dot" color={connectionColors[device.conn_state]}>
        {connections[device.conn_state]}
      </Badge>
      <Badge size="xs" variant="default">{platformTag}</Badge>
      {device.battery_pct !== null && (
        <Badge
          size="xs"
          variant="light"
          color={device.charging ? 'teal' : 'gray'}
          leftSection={device.charging ? <BatteryCharging size={11} /> : undefined}
        >
          {device.battery_pct}%
        </Badge>
      )}
      {device.task_state === 'running' && (
        <Badge size="xs" variant="light" color="indigo" leftSection={<Loader size={10} />}>
          执行中
        </Badge>
      )}
      {device.conn_state === 'sleeping' && (
        <Text size="xs" c="dimmed">{desktops[device.desktop_state]}</Text>
      )}
    </Group>
  )
}
