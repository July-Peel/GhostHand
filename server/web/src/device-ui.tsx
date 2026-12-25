import type { ReactNode } from 'react'
import { Badge, Group, Modal, Text, ThemeIcon, Tooltip } from '@mantine/core'
import { BatteryCharging, Bot, Monitor, Server, Smartphone } from 'lucide-react'
import type { Device } from './api'

export const connections: Record<Device['conn_state'], string> = {
  online: '在线',
  unstable: '不稳定',
  sleeping: '休眠',
  offline: '离线',
}

export const connectionColors: Record<Device['conn_state'], string> = {
  online: 'teal',
  unstable: 'yellow',
  sleeping: 'blue',
  offline: 'gray',
}

export const desktops: Record<Device['desktop_state'], string> = {
  unlocked: '桌面可用',
  locked: '已锁屏',
  screen_off: '熄屏',
  no_session: '未登录',
  headless: '无界面',
}

export const helpers: Record<Device['helper_state'], string> = {
  ready: '就绪',
  restarting: '恢复中',
  unavailable: '不可用',
  none: '无需执行器',
}

export function platformColor(platform: Device['platform']): string {
  switch (platform) {
    case 'windows': return 'blue'
    case 'android': return 'teal'
    case 'linux': return 'indigo'
    case 'chat': return 'violet'
  }
}

export function DeviceIcon({ device, size = 'md' }: { device: Pick<Device, 'platform'>; size?: 'sm' | 'md' | 'lg' }) {
  const Icon = { windows: Monitor, android: Smartphone, linux: Server, chat: Bot }[device.platform]
  const iconSize = size === 'sm' ? 14 : size === 'lg' ? 20 : 16
  return (
    <ThemeIcon size={size} radius="md" variant="light" color={platformColor(device.platform)}>
      <Icon size={iconSize} aria-hidden="true" />
    </ThemeIcon>
  )
}

export function Connection({ state }: { state: Device['conn_state'] }) {
  return (
    <Badge size="xs" variant="dot" color={connectionColors[state]}>
      {connections[state]}
    </Badge>
  )
}

export function Battery({ device }: { device: Pick<Device, 'battery_pct' | 'charging'> }) {
  if (device.battery_pct === null) return null
  return (
    <Tooltip label={device.charging ? '充电中' : '电量'}>
      <Group gap={3} wrap="nowrap" className="tabular-nums">
        {device.charging && <BatteryCharging size={13} color="var(--mantine-color-teal-6)" />}
        <Text size="xs" c="dimmed" fw={500}>{device.battery_pct}%</Text>
      </Group>
    </Tooltip>
  )
}

export function Panel({ title, close, children, size = 'lg' }: {
  title: string
  className?: string
  close: () => void
  children: ReactNode
  size?: string | number
}) {
  return (
    <Modal opened onClose={close} title={title} size={size}>
      {children}
    </Modal>
  )
}
