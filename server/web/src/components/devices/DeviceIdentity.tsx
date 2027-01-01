import { Bot, Monitor, Server, Smartphone } from 'lucide-react'
import type { Device } from '../../api'
import { platformTone } from '../../device-ui'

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
  const tone = platformTone(device.platform)
  const box = compact ? 28 : 36
  return (
    <span
      className="inline-flex flex-none items-center justify-center rounded-[10px]"
      style={{ width: box, height: box, background: tone.bg, color: tone.fg }}
    >
      <DeviceGlyph platform={device.platform} size={compact ? 15 : 18} />
    </span>
  )
}
