import { useMemo } from 'react'
import { Bot, LayoutGrid, LogOut, PanelLeftClose, PanelLeftOpen, Plus, Search, Settings } from 'lucide-react'
import type { Device } from '../../api'
import { connectionColors } from '../../device-ui'
import { DeviceIdentity } from './DeviceIdentity'
import { Brand, ColorSchemeToggle } from '../../main'
import { useMaofanTheme } from '../../theme'

function deviceRailPriority(device: Device): number {
  switch (device.conn_state) {
    case 'online': return 0
    case 'unstable': return 1
    case 'sleeping': return 2
    default: return 3
  }
}

export function DeviceRail({
  devices,
  activeDeviceId,
  isOverview,
  isFreeChat,
  isPairing,
  settingsActive,
  freeChatEnabled,
  onSelectOverview,
  onSelectFreeChat,
  onSelectDevice,
  onSelectPairing,
  onSelectSettings,
  onOpenSearch,
  onLogout,
  loggingOut,
  mobile = false,
}: {
  devices: Device[]
  activeDeviceId: string | null
  isOverview: boolean
  isFreeChat: boolean
  isPairing: boolean
  settingsActive: boolean
  freeChatEnabled: boolean
  onSelectOverview: () => void
  onSelectFreeChat: () => void
  onSelectDevice: (device: Device) => void
  onSelectPairing: () => void
  onSelectSettings: () => void
  onOpenSearch: () => void
  onLogout: () => void
  loggingOut?: boolean
  mobile?: boolean
}) {
  const { sidebarCollapsed, toggleSidebar } = useMaofanTheme()
  const collapsed = !mobile && sidebarCollapsed
  const showDeviceList = !isOverview
  const sortedDevices = useMemo(
    () => (showDeviceList ? [...devices].sort((a, b) => deviceRailPriority(a) - deviceRailPriority(b)) : []),
    [devices, showDeviceList],
  )
  const onlineCount = devices.filter(d => d.conn_state === 'online' || d.conn_state === 'unstable').length

  return (
    <aside className={mobile ? 'flex flex-col h-full p-4 bg-[var(--mf-card)]' : 'mf-sidebar'}>
      <button type="button" className="mf-brand" onClick={onSelectOverview} aria-label="返回设备总览">
        <Brand compact={collapsed} />
      </button>

      <div className={`flex flex-col flex-none ${collapsed ? 'items-center gap-1' : 'gap-0.5'}`}>
        <button
          type="button"
          className={`mf-nav-item ${isOverview ? 'is-active' : ''}`}
          title="设备总览"
          onClick={onSelectOverview}
        >
          <LayoutGrid size={18} className="flex-none" />
          {!collapsed && (
            <>
              <span className="mf-nav-label truncate flex-1">设备总览</span>
              <span
                className="mf-nav-meta text-[11px] font-semibold px-1.5 py-0.5 rounded-full tabular-nums"
                style={{
                  background: isOverview ? 'rgba(255,255,255,0.18)' : 'var(--mf-ok-bg)',
                  color: isOverview ? 'var(--mf-primary-fg)' : 'var(--mf-ok-fg)',
                }}
              >
                {onlineCount}/{devices.length}
              </span>
            </>
          )}
        </button>

        {freeChatEnabled && (
          <button
            type="button"
            className={`mf-nav-item ${isFreeChat ? 'is-active' : ''}`}
            title="随意闲聊"
            onClick={onSelectFreeChat}
          >
            <Bot size={18} className="flex-none" />
            {!collapsed && <span className="mf-nav-label truncate flex-1">随意闲聊</span>}
          </button>
        )}

        <button
          type="button"
          className="mf-nav-item"
          title="快速跳转 (Ctrl+K)"
          onClick={onOpenSearch}
        >
          <Search size={18} className="flex-none" />
          {!collapsed && (
            <>
              <span className="mf-nav-label truncate flex-1">快速搜索</span>
              <kbd
                className="mf-nav-meta text-[10px] px-1.5 py-0.5 rounded border"
                style={{ borderColor: 'var(--mf-border)', color: 'var(--mf-muted)', background: 'var(--mf-card-subtle)' }}
              >
                ⌘K
              </kbd>
            </>
          )}
        </button>
      </div>

      {showDeviceList ? (
        <>
          {collapsed ? (
            <div className="my-2.5 mx-2 border-t flex-none" style={{ borderColor: 'var(--mf-border)' }} />
          ) : (
            <div
              className="mf-sidebar-section-label mt-3 mb-1.5 px-2.5 text-[11px] font-semibold uppercase tracking-wider flex items-center justify-between flex-none"
              style={{ color: 'var(--mf-muted)' }}
            >
              <span>设备列表</span>
              <span className="tabular-nums">{devices.length}</span>
            </div>
          )}

          <div className={`mf-rail-scroll flex-1 min-h-0 overflow-y-auto flex flex-col ${collapsed ? 'items-center gap-1' : 'gap-0.5 pr-0.5'}`}>
            {sortedDevices.map(device => {
              const active = activeDeviceId === device.id
              return (
                <button
                  key={device.id}
                  type="button"
                  className={`mf-nav-item ${active ? 'is-active' : ''}`}
                  title={`${device.name}${device.os_version ? ` · ${device.os_version}` : ''}`}
                  onClick={() => onSelectDevice(device)}
                >
                  <span className="relative flex-none">
                    <DeviceIdentity device={device} compact />
                    <span
                      className="absolute -bottom-0.5 -right-0.5 h-2.5 w-2.5 rounded-full border-2"
                      style={{
                        background: connectionColors[device.conn_state],
                        borderColor: active ? 'var(--mf-primary)' : 'var(--mf-card)',
                      }}
                    />
                  </span>
                  {!collapsed && (
                    <span className="mf-nav-label min-w-0 flex-1 flex flex-col leading-tight">
                      <span className="truncate text-[13px] font-medium">{device.name}</span>
                      <span
                        className="truncate text-[11px]"
                        style={{ color: active ? 'rgba(255,255,255,0.7)' : 'var(--mf-muted)' }}
                      >
                        {device.os_version || device.arch || '设备'}
                      </span>
                    </span>
                  )}
                </button>
              )
            })}
          </div>
        </>
      ) : (
        <div className="flex-1 min-h-0" />
      )}

      <div
        className={`pt-2.5 mt-2 border-t flex flex-col flex-none ${collapsed ? 'items-center gap-1' : 'gap-0.5'}`}
        style={{ borderColor: 'var(--mf-border)' }}
      >
        <button
          type="button"
          className={`mf-nav-item ${isPairing ? 'is-active' : ''}`}
          title="添加设备"
          onClick={onSelectPairing}
        >
          <Plus size={18} className="flex-none" />
          {!collapsed && <span className="mf-nav-label truncate flex-1">添加设备</span>}
        </button>

        <button
          type="button"
          className={`mf-nav-item ${settingsActive ? 'is-active' : ''}`}
          title="系统与主题"
          onClick={onSelectSettings}
        >
          <Settings size={18} className="flex-none" />
          {!collapsed && <span className="mf-nav-label truncate flex-1">系统与主题</span>}
        </button>

        <button
          type="button"
          className="mf-nav-item"
          title="退出登录"
          disabled={loggingOut}
          onClick={onLogout}
          style={{ color: 'var(--mf-muted)' }}
        >
          <LogOut size={17} className="flex-none" />
          {!collapsed && <span className="mf-nav-label truncate flex-1">退出登录</span>}
        </button>
      </div>

      <div className="mf-sidebar-foot flex-none">
        <ColorSchemeToggle />
        {!mobile && (
          <button
            type="button"
            className="mf-icon-btn"
            title={sidebarCollapsed ? '展开侧边栏' : '折叠侧边栏'}
            aria-label={sidebarCollapsed ? '展开侧边栏' : '折叠侧边栏'}
            onClick={toggleSidebar}
          >
            {sidebarCollapsed ? <PanelLeftOpen size={16} /> : <PanelLeftClose size={16} />}
          </button>
        )}
      </div>
    </aside>
  )
}
