/**
 * Pin-UI 风格左侧悬浮感快捷导航栏：以弹簧共享激活胶囊实现总览、设备与设置之间的平滑切换。
 */
import { useMemo } from 'react'
import { motion, useReducedMotion } from 'motion/react'
import { LayoutGrid, Settings } from 'lucide-react'
import type { Device } from '../../api'
import { DeviceIdentity } from './DeviceIdentity'

/**
 * 生成左侧紧凑导航栏显示的设备名称两位缩写。
 */
function deviceAbbrev(name: string): string {
  const clean = name.trim()
  if (!clean) return '?'
  return Array.from(clean).slice(0, 2).join('')
}

/**
 * 计算左侧设备轨道的排序权重：在线设备优先排在上方，其余状态按休眠、离线依次排列。
 */
function deviceRailPriority(device: Device): number {
  switch (device.conn_state) {
    case 'online':
      return 0
    case 'unstable':
      return 1
    case 'sleeping':
      return 2
    default:
      return 3
  }
}

/**
 * 渲染工作台子页面左侧 Pin-UI 设备快捷切换轨道。
 */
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
  const reduced = useReducedMotion()
  const spring = reduced
    ? { duration: 0.01 }
    : { type: 'spring' as const, stiffness: 460, damping: 32, mass: 0.72 }
  const sortedDevices = useMemo(
    () => [...devices].sort((a, b) => deviceRailPriority(a) - deviceRailPriority(b)),
    [devices],
  )

  return (
    <nav className="device-rail" aria-label="快捷导航栏">
      <div className="device-rail-top">
        <motion.button
          type="button"
          className="rail-slot rail-overview-btn"
          title="返回设备总览"
          aria-label="设备总览"
          whileHover={reduced ? undefined : { scale: 1.04 }}
          whileTap={reduced ? undefined : { scale: 0.96 }}
          onClick={onSelectOverview}
        >
          <span className="rail-slot-inner">
            <span className="rail-slot-icon"><LayoutGrid size={18} aria-hidden="true" /></span>
            <span className="rail-slot-label">总览</span>
          </span>
        </motion.button>
      </div>

      <div className="device-rail-list" role="list" aria-label="设备切换">
        {sortedDevices.map(device => {
          const active = activeDeviceId === device.id
          return (
            <motion.button
              key={device.id}
              type="button"
              role="listitem"
              className={'rail-slot' + (active ? ' is-active' : '')}
              aria-current={active ? 'page' : undefined}
              title={`${device.name}（${device.os_version}）`}
              aria-label={`切换到 ${device.name}`}
              whileHover={reduced ? undefined : { scale: 1.04 }}
              whileTap={reduced ? undefined : { scale: 0.96 }}
              onClick={() => onSelectDevice(device)}
            >
              {active && (
                <motion.span
                  layoutId="pin-rail-active"
                  className="rail-active-bg"
                  transition={spring}
                />
              )}
              <span className="rail-slot-inner">
                <span className={`rail-status-dot ${device.conn_state}`} aria-hidden="true" />
                <DeviceIdentity device={device} compact />
                <span className="rail-slot-label">{deviceAbbrev(device.name)}</span>
              </span>
            </motion.button>
          )
        })}
      </div>

      <div className="device-rail-bottom">
        <motion.button
          type="button"
          className={'rail-slot' + (settingsActive ? ' is-active' : '')}
          aria-current={settingsActive ? 'page' : undefined}
          title="系统设置"
          aria-label="系统设置"
          whileHover={reduced ? undefined : { scale: 1.04 }}
          whileTap={reduced ? undefined : { scale: 0.96 }}
          onClick={onSelectSettings}
        >
          {settingsActive && (
            <motion.span
              layoutId="pin-rail-active"
              className="rail-active-bg"
              transition={spring}
            />
          )}
          <span className="rail-slot-inner">
            <span className="rail-slot-icon">
              <Settings size={18} aria-hidden="true" />
            </span>
            <span className="rail-slot-label">设置</span>
          </span>
        </motion.button>
      </div>
    </nav>
  )
}
