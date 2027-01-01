import type { ReactNode } from 'react'
import { BatteryCharging, Bot, Monitor, Server, Smartphone } from 'lucide-react'
import type { Device } from './api'
import { MfBadge, MfModal } from './ui/Primitives'

export const connections: Record<Device['conn_state'], string> = {
  online: '在线',
  unstable: '不稳定',
  sleeping: '休眠',
  offline: '离线',
}

export const connectionTones: Record<Device['conn_state'], 'ok' | 'warn' | 'info' | 'muted'> = {
  online: 'ok',
  unstable: 'warn',
  sleeping: 'info',
  offline: 'muted',
}

export const connectionColors: Record<Device['conn_state'], string> = {
  online: '#25b865',
  unstable: '#f0b429',
  sleeping: '#18a3ba',
  offline: '#98a2b3',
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

export function platformTone(platform: Device['platform']): { bg: string; fg: string } {
  switch (platform) {
    case 'windows':
      return { bg: 'var(--mf-info-bg)', fg: 'var(--mf-info-fg)' }
    case 'android':
      return { bg: 'var(--mf-ok-bg)', fg: 'var(--mf-ok-fg)' }
    case 'linux':
      return { bg: 'var(--mf-warn-bg)', fg: 'var(--mf-warn-fg)' }
    case 'chat':
      return { bg: 'var(--mf-muted-bg)', fg: 'var(--mf-ink)' }
  }
}

export function DeviceIcon({ device, size = 'md' }: { device: Pick<Device, 'platform'>; size?: 'sm' | 'md' | 'lg' }) {
  const Icon = { windows: Monitor, android: Smartphone, linux: Server, chat: Bot }[device.platform]
  const box = size === 'sm' ? 26 : size === 'lg' ? 40 : 32
  const iconSize = size === 'sm' ? 14 : size === 'lg' ? 19 : 16
  const tone = platformTone(device.platform)
  return (
    <span
      className="inline-flex flex-none items-center justify-center rounded-[10px]"
      style={{ width: box, height: box, background: tone.bg, color: tone.fg }}
    >
      <Icon size={iconSize} aria-hidden="true" />
    </span>
  )
}

export function Connection({ state }: { state: Device['conn_state'] }) {
  return (
    <MfBadge tone={connectionTones[state]} size="sm" dot>
      {connections[state]}
    </MfBadge>
  )
}

export function Battery({ device }: { device: Pick<Device, 'battery_pct' | 'charging'> }) {
  if (device.battery_pct === null) return null
  return (
    <span
      title={device.charging ? '充电中' : '电量'}
      className="inline-flex items-center gap-1 text-[12px] font-medium tabular-nums"
      style={{ color: 'var(--mf-muted)' }}
    >
      {device.charging && <BatteryCharging size={13} style={{ color: 'var(--mf-ok-fg)' }} />}
      <span>{device.battery_pct}%</span>
    </span>
  )
}

export function Panel({ title, close, children, size = 'lg' }: {
  title: string
  className?: string
  close: () => void
  children: ReactNode
  size?: 'sm' | 'md' | 'lg' | 'xl' | string | number
}) {
  const mapped: 'sm' | 'md' | 'lg' | 'xl' =
    size === 'sm' || size === 'md' || size === 'lg' || size === 'xl' ? size : 'lg'
  return (
    <MfModal opened onClose={close} title={title} size={mapped}>
      {children}
    </MfModal>
  )
}
