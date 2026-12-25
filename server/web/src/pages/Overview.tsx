import { useEffect, useLayoutEffect, useMemo, useRef } from 'react'
import { Bot, LoaderCircle, Plus, Wifi } from 'lucide-react'
import type { Device } from '../api'
import { DeviceCard } from '../components/devices/DeviceCard'
import { DeviceIcon, connections } from '../device-ui'
import { PinChips } from '../components/pin-ui/Chips'
import { SearchCard } from '../components/pin-ui/SearchCard'
import type { SearchCardItem } from '../components/pin-ui/models'
import { useOverviewStore } from '../state/overview'
import { useProbeStore } from '../state/probeStore'
import { isDevMockEnabled, setDevMockEnabled } from '../mocks/probes'

function isOnline(device: Device) {
  return device.conn_state === 'online' || device.conn_state === 'unstable'
}

function overviewPriority(device: Device) {
  if (isOnline(device)) return device.ssh_managed ? 1 : 0
  return device.ssh_managed ? 2 : 3
}

export function OverviewPage({
  devices,
  loading,
  error,
  onRetry,
  freeChatEnabled,
  onOpenFreeChat,
  onAddDevice,
  onOpenDetail,
  onOpenChat,
  onOpenProbe,
  onToggleMock,
}: {
  devices: Device[]
  loading: boolean
  error: string | null
  onRetry: () => void
  freeChatEnabled: boolean
  onOpenFreeChat: () => void
  onAddDevice: () => void
  onOpenDetail: (device: Device) => void
  onOpenChat: (device: Device) => void
  onOpenProbe: (device: Device, targetId?: string | null, tab?: 'host' | 'latency') => void
  onToggleMock: () => void
}) {
  const scrollerRef = useRef<HTMLDivElement>(null)
  const filter = useOverviewStore(s => s.filter)
  const group = useOverviewStore(s => s.group)
  const savedScroll = useOverviewStore(s => s.scrollTop)
  const lastFocusedId = useOverviewStore(s => s.lastFocusedDeviceId)
  const setFilter = useOverviewStore(s => s.setFilter)
  const setGroup = useOverviewStore(s => s.setGroup)
  const setScrollTop = useOverviewStore(s => s.setScrollTop)
  const setLastFocusedDeviceId = useOverviewStore(s => s.setLastFocusedDeviceId)
  const streamStatus = useProbeStore(s => s.streamStatus)
  const devMock = isDevMockEnabled()

  // Restore scroll position & card focus when returning from sub-pages (Stage 2 B03 #5).
  useLayoutEffect(() => {
    const el = scrollerRef.current
    if (el && savedScroll > 0) {
      el.scrollTop = savedScroll
    }
  }, [savedScroll])

  useEffect(() => {
    if (!lastFocusedId) return
    const cardBtn = document.querySelector<HTMLButtonElement>(
      `[data-device-card="${CSS.escape(lastFocusedId)}"] .device-card-name-btn`,
    )
    if (cardBtn) {
      cardBtn.focus({ preventScroll: true })
    }
  }, [lastFocusedId])

  const allGroups = useMemo(() => {
    const names = new Set<string>()
    for (const d of devices) names.add(d.group || '未分组')
    return ['all', ...Array.from(names)]
  }, [devices])

  // 仅排序总览的副本，同一优先级保留接口返回的顺序。
  const sortedDevices = useMemo(
    () => [...devices].sort((a, b) => overviewPriority(a) - overviewPriority(b)),
    [devices],
  )

  const visibleDevices = useMemo(() => {
    const needle = filter.trim().toLowerCase()
    return sortedDevices.filter(d => {
      const g = d.group || '未分组'
      if (group !== 'all' && g !== group) return false
      return !needle || [d.name, d.os_version, g, d.id].some(f => f.toLowerCase().includes(needle))
    })
  }, [sortedDevices, filter, group])
  const showGroup = group === 'all' && allGroups.length > 2
  const sectionName = group !== 'all' ? group : allGroups.length === 2 ? allGroups[1] : '全部设备'

  const searchItems = useMemo<SearchCardItem[]>(() => {
    const toneByPlatform: Record<Device['platform'], SearchCardItem['tileTone']> = {
      windows: 'blue',
      android: 'emerald',
      linux: 'indigo',
      chat: 'amber',
    }
    return sortedDevices.map(device => ({
      id: device.id,
      title: device.name,
      subtitle: `${device.group || '未分组'} · ${device.os_version || device.arch}`,
      meta: connections[device.conn_state],
      keywords: [device.id, device.group, device.os_version, device.platform],
      icon: <DeviceIcon device={device} />,
      tileTone: toneByPlatform[device.platform] ?? 'slate',
    }))
  }, [sortedDevices])

  const onlineCount = devices.filter(isOnline).length
  const sleepingCount = devices.filter(d => d.conn_state === 'sleeping').length

  function rememberAnd(device: Device, fn: () => void) {
    setLastFocusedDeviceId(device.id)
    fn()
  }

  return (
    <div
      ref={scrollerRef}
      className="overview-page"
      onScroll={e => setScrollTop(e.currentTarget.scrollTop)}
    >
      <div className="overview-inner">
        <header className="overview-hero">
          <div>
            <h1>设备总览</h1>
            <p className="overview-stats">
              <span>共 {devices.length} 台设备</span>
              <span className="status-sep">·</span>
              <span className="stat-online">{onlineCount} 台在线</span>
              {sleepingCount > 0 && (
                <>
                  <span className="status-sep">·</span>
                  <span className="stat-sleeping">{sleepingCount} 台休眠</span>
                </>
              )}
              {streamStatus === 'reconnecting' && (
                <>
                  <span className="status-sep">·</span>
                  <span className="stat-warn"><Wifi size={12} /> 探针流重新连接中…</span>
                </>
              )}
            </p>
          </div>

          <div className="overview-hero-actions">
            {import.meta.env.DEV && (
              <button
                type="button"
                className="secondary-button"
                onClick={() => {
                  setDevMockEnabled(!devMock)
                  onToggleMock()
                }}
              >
                {devMock ? '关闭开发夹具' : '启用 2.0 开发夹具'}
              </button>
            )}
            {freeChatEnabled && (
              <button type="button" className="secondary-button" onClick={onOpenFreeChat}>
                <Bot size={15} aria-hidden="true" />
                <span>随意闲聊</span>
              </button>
            )}
            <button type="button" className="primary-button" onClick={onAddDevice}>
              <Plus size={16} aria-hidden="true" />
              <span>添加设备</span>
            </button>
          </div>
        </header>

        <div className="overview-toolbar">
          <SearchCard
            query={filter}
            onQueryChange={setFilter}
            items={searchItems}
            placeholder="按名称、系统、分组或 ID 搜索设备…"
            heading="设备快速跳转"
            emptyText="没有符合条件的设备"
            categories={allGroups.length > 2 ? allGroups.map(name => ({
              value: name,
              label: name === 'all' ? '全部' : name,
            })) : undefined}
            activeCategory={group}
            onCategoryChange={setGroup}
            onSelect={item => {
              const matched = devices.find(d => d.id === item.id)
              if (matched) rememberAnd(matched, () => onOpenDetail(matched))
            }}
          />
          {allGroups.length > 2 && (
            <PinChips
              ariaLabel="设备分组筛选"
              value={group}
              onSelect={setGroup}
              items={allGroups.map(name => ({
                id: name,
                label: name === 'all' ? '全部' : name,
              }))}
            />
          )}
        </div>

        {loading && (
          <p className="centered-state" role="status">
            <LoaderCircle size={20} className="spin" /> 正在加载设备列表…
          </p>
        )}
        {error && (
          <div className="centered-state" role="alert">
            <p>{error}</p>
            <button type="button" className="secondary-button" onClick={onRetry}>重试</button>
          </div>
        )}
        {!loading && !error && devices.length === 0 && (
          <div className="centered-state">
            <p>暂无已接入设备。</p>
            <button type="button" className="primary-button" onClick={onAddDevice}>
              <Plus size={16} aria-hidden="true" /> 立即接入设备
            </button>
          </div>
        )}
        {!loading && !error && devices.length > 0 && visibleDevices.length === 0 && (
          <p className="probe-empty-note">没有符合筛选条件的设备。</p>
        )}

        {visibleDevices.length > 0 && (
          <section className="overview-group" aria-label={sectionName}>
            <h2 className="overview-group-title">{sectionName} <span>{visibleDevices.length}</span></h2>
            <div className="device-card-grid">
              {visibleDevices.map((device, idx) => (
                <DeviceCard
                  key={device.id}
                  device={device}
                  showGroup={showGroup}
                  index={idx}
                  focused={device.id === lastFocusedId}
                  onOpenDetail={d => rememberAnd(d, () => onOpenDetail(d))}
                  onOpenChat={d => rememberAnd(d, () => onOpenChat(d))}
                  onOpenProbe={(d, targetId, tab) => rememberAnd(d, () => onOpenProbe(d, targetId, tab))}
                />
              ))}
            </div>
          </section>
        )}
      </div>
    </div>
  )
}
