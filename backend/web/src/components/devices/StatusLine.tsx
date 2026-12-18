import { BatteryCharging, LoaderCircle } from 'lucide-react'
import type { Device } from '../../api'
import { connections, desktops } from '../../device-ui'

export function StatusLine({ device }: { device: Device }) {
  return (
    <div className="status-line">
      <span className={'connection ' + device.conn_state}>
        <span aria-hidden="true" />
        {connections[device.conn_state]}
      </span>
      <span className="status-sep" aria-hidden="true">·</span>
      <span className="status-meta">
        {device.ssh_managed ? 'SSH 接入' : device.platform === 'windows' ? 'Windows Agent' : device.platform === 'android' ? 'Android Agent' : device.platform === 'linux' ? 'Linux Agent' : '直连对话'}
      </span>
      {device.battery_pct !== null && (
        <>
          <span className="status-sep" aria-hidden="true">·</span>
          <span className="battery" title={device.charging ? '充电中' : '当前电量'}>
            {device.charging && <BatteryCharging size={13} aria-label="充电中" />}
            {device.battery_pct}%
          </span>
        </>
      )}
      {device.task_state === 'running' && (
        <>
          <span className="status-sep" aria-hidden="true">·</span>
          <span className="status-running"><LoaderCircle size={12} className="spin" aria-hidden="true" /> 执行中</span>
        </>
      )}
      {device.conn_state === 'sleeping' && (
        <>
          <span className="status-sep" aria-hidden="true">·</span>
          <span className="status-sleep-hint">{desktops[device.desktop_state]}</span>
        </>
      )}
    </div>
  )
}
