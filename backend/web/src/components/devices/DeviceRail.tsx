import { LayoutGrid, Settings } from 'lucide-react'
import type { Device } from '../../api'
import { DeviceIdentity } from './DeviceIdentity'
import { SharedIcon } from '../../motion/SharedIcon'

function deviceAbbrev(name: string): string {
  const clean = name.trim()
  if (!clean) return '?'
  return Array.from(clean).slice(0, 2).join('')
}

export function DeviceRail({
  devices,
  activeDeviceId,
  settingsActive,
  onSelectOverview,
  onSelectDevice,
  onSelectSettings,
}: {
  devices: Device[]
  activeDeviceId: string | null
  settingsActive: boolean
  onSelectOverview: () => void
  onSelectDevice: (device: Device) => void
  onSelectSettings: () => void
}) {
  return (
    <nav className="device-rail" aria-label="快捷导航栏">
      <div className="device-rail-top">
        <button
          type="button"
          className="rail-slot rail-overview-btn"
          title="返回设备总览"
          aria-label="设备总览"
          onClick={onSelectOverview}
        >
          <span className="rail-slot-icon"><LayoutGrid size={18} aria-hidden="true" /></span>
          <span className="rail-slot-label">总览</span>
        </button>
      </div>

      <div className="device-rail-list" role="list" aria-label="设备切换">
        {devices.map(device => {
          const active = activeDeviceId === device.id
          return (
            <button
              key={device.id}
              type="button"
              role="listitem"
              className={'rail-slot' + (active ? ' is-active' : '')}
              aria-current={active ? 'page' : undefined}
              title={`${device.name}（${device.os_version}）`}
              aria-label={`切换到 ${device.name}`}
              onClick={() => onSelectDevice(device)}
            >
              <span className={`rail-status-dot ${device.conn_state}`} aria-hidden="true" />
              <DeviceIdentity device={device} compact />
              <span className="rail-slot-label">{deviceAbbrev(device.name)}</span>
            </button>
          )
        })}
      </div>

      <div className="device-rail-bottom">
        <button
          type="button"
          className={'rail-slot' + (settingsActive ? ' is-active' : '')}
          aria-current={settingsActive ? 'page' : undefined}
          title="系统设置"
          aria-label="系统设置"
          onClick={onSelectSettings}
        >
          <SharedIcon
            anchorKey="settings"
            platform="settings"
            label="系统设置"
            color="#4f46e5"
            className="rail-slot-icon"
          >
            <Settings size={18} aria-hidden="true" />
          </SharedIcon>
          <span className="rail-slot-label">设置</span>
        </button>
      </div>
    </nav>
  )
}
