import { Bot, Monitor, Server, Smartphone } from 'lucide-react'
import type { Device } from '../../api'
import { SharedIcon } from '../../motion/SharedIcon'

export function platformAnchorColor(platform: Device['platform']): string {
  switch (platform) {
    case 'windows': return '#1d4ed8'
    case 'android': return '#047857'
    case 'linux': return '#4f46e5'
    case 'chat': return '#6366f1'
  }
}

export function DeviceGlyph({ platform, size = 19 }: { platform: Device['platform']; size?: number }) {
  const Icon = { windows: Monitor, android: Smartphone, linux: Server, chat: Bot }[platform]
  return <Icon size={size} aria-hidden="true" />
}

export function DeviceIdentity({
  device,
  anchorPrefix = 'device',
  compact = false,
}: {
  device: Device
  anchorPrefix?: string
  compact?: boolean
}) {
  const anchorKey = `${anchorPrefix}/${device.id}`
  return (
    <SharedIcon
      anchorKey={anchorKey}
      platform={device.platform}
      label={device.name}
      color={platformAnchorColor(device.platform)}
      className={`device-icon ${device.platform}${compact ? ' is-compact' : ''}`}
    >
      <DeviceGlyph platform={device.platform} size={compact ? 17 : 19} />
    </SharedIcon>
  )
}
