import { Bot, Monitor, Server, Smartphone } from 'lucide-react'
import { ThemeIcon } from '@mantine/core'
import type { Device } from '../../api'
import { platformColor } from '../../device-ui'

export function DeviceGlyph({ platform, size = 16 }: { platform: Device['platform']; size?: number }) {
  const Icon = { windows: Monitor, android: Smartphone, linux: Server, chat: Bot }[platform]
  return <Icon size={size} aria-hidden="true" />
}

export function DeviceIdentity({
  device,
  compact = false,
}: {
  device: Pick<Device, 'platform'>
  compact?: boolean
}) {
  return (
    <ThemeIcon
      size={compact ? 28 : 36}
      radius="md"
      variant="light"
      color={platformColor(device.platform)}
    >
      <DeviceGlyph platform={device.platform} size={compact ? 15 : 18} />
    </ThemeIcon>
  )
}
