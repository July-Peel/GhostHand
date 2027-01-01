import { BatteryCharging } from 'lucide-react'
import type { Device } from '../../api'
import { connections, connectionTones, desktops } from '../../device-ui'
import { MfBadge, MfSpinner } from '../../ui/Primitives'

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
    <div className="flex items-center gap-1.5 flex-wrap">
      <MfBadge tone={connectionTones[device.conn_state]} size="sm" dot>
        {connections[device.conn_state]}
      </MfBadge>
      <MfBadge tone="muted" size="sm">{platformTag}</MfBadge>
      {device.battery_pct !== null && (
        <MfBadge tone={device.charging ? 'ok' : 'muted'} size="sm">
          {device.charging && <BatteryCharging size={11} />}
          {device.battery_pct}%
        </MfBadge>
      )}
      {device.task_state === 'running' && (
        <MfBadge tone="info" size="sm">
          <MfSpinner size={10} />
          执行中
        </MfBadge>
      )}
      {device.conn_state === 'sleeping' && (
        <span className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>{desktops[device.desktop_state]}</span>
      )}
    </div>
  )
}
