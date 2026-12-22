/**
 * 设备平台图标标识组件：统一展示 Windows、Android、Linux 与直连对话图标徽章。
 */
import { Bot, Monitor, Server, Smartphone } from 'lucide-react'
import type { Device } from '../../api'

/**
 * 返回设备平台对应的语义强调色值。
 */
export function platformAnchorColor(platform: Device['platform']): string {
  switch (platform) {
    case 'windows': return '#0284c7'
    case 'android': return '#059669'
    case 'linux': return '#4f46e5'
    case 'chat': return '#6366f1'
  }
}

/**
 * 根据平台类型渲染对应的矢量设备图标。
 */
export function DeviceGlyph({ platform, size = 19 }: { platform: Device['platform']; size?: number }) {
  const Icon = { windows: Monitor, android: Smartphone, linux: Server, chat: Bot }[platform]
  return <Icon size={size} aria-hidden="true" />
}

/**
 * 渲染统一 Pin-UI 风格的设备平台图标徽章。
 */
export function DeviceIdentity({
  device,
  compact = false,
}: {
  device: Device
  anchorPrefix?: string
  compact?: boolean
}) {
  return (
    <span className={`device-icon ${device.platform}${compact ? ' is-compact' : ''}`}>
      <DeviceGlyph platform={device.platform} size={compact ? 17 : 19} />
    </span>
  )
}
