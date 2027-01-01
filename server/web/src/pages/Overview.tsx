import { useEffect, useLayoutEffect, useMemo, useRef } from 'react'
import { createPortal } from 'react-dom'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Activity, ArrowDown, ArrowUp, Ban, Bot, Cpu, Plus, Search, Server, Wifi, X } from 'lucide-react'
import { devicesKey, errorText } from '../api'
import type { Device, DevicesResponse } from '../api'
import { DeviceCard, formatRateBps } from '../components/devices/DeviceCard'
import { useSortableList } from '../components/common/useSortableList'
import { reorderDevices } from '../services/devices'
import { useOverviewStore } from '../state/overview'
import { useProbeStore } from '../state/probeStore'
import { isDevMockEnabled, setDevMockEnabled } from '../mocks/probes'
import { notifications } from '../ui/Toast'
import { MfBadge, MfButton, MfProgress, MfSegmented, MfSpinner } from '../ui/Primitives'

function isOnline(device: Device) {
  return device.conn_state === 'online' || device.conn_state === 'unstable'
}

function defaultTieBreak(device: Device) {
  if (isOnline(device)) return device.ssh_managed ? 1 : 0
  return device.ssh_managed ? 2 : 3
}

function sortOverviewDevices(devices: Device[]): Device[] {
  return [...devices].sort((a, b) => {
    const onlineDiff = (isOnline(b) ? 1 : 0) - (isOnline(a) ? 1 : 0)
    if (onlineDiff !== 0) return onlineDiff
    const orderA = a.sort_order ?? 0
    const orderB = b.sort_order ?? 0
    if (orderA !== orderB) return orderA - orderB
    const tieDiff = defaultTieBreak(a) - defaultTieBreak(b)
    if (tieDiff !== 0) return tieDiff
    return a.name.localeCompare(b.name, 'zh-CN')
  })
}

function mergeVisibleOrder(fullIds: string[], nextVisibleIds: string[]): string[] {
  const visibleSet = new Set(nextVisibleIds)
  let cursor = 0
  return fullIds.map(id => (visibleSet.has(id) ? nextVisibleIds[cursor++] : id))
}

export function OverviewPage({
  devices,
  csrfToken,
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
  csrfToken: string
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
  const client = useQueryClient()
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
  const hostSnapshots = useProbeStore(s => s.hostSnapshots)
  const devMock = isDevMockEnabled()

  useLayoutEffect(() => {
    const el = scrollerRef.current
    if (el && savedScroll > 0) el.scrollTop = savedScroll
  }, [savedScroll])

  useEffect(() => {
    if (!lastFocusedId) return
    const cardBtn = document.querySelector<HTMLButtonElement>(
      `[data-device-card="${CSS.escape(lastFocusedId)}"] .device-card-name-btn`,
    )
    if (cardBtn) cardBtn.focus({ preventScroll: true })
  }, [lastFocusedId])

  const allGroups = useMemo(() => {
    const names = new Set<string>()
    for (const d of devices) names.add(d.group || '未分组')
    return ['all', ...Array.from(names)]
  }, [devices])

  const sortedDevices = useMemo(() => sortOverviewDevices(devices), [devices])

  const visibleDevices = useMemo(() => {
    const needle = filter.trim().toLowerCase()
    return sortedDevices.filter(d => {
      const g = d.group || '未分组'
      if (group !== 'all' && g !== group) return false
      return !needle || [d.name, d.os_version, g, d.id].some(f => f.toLowerCase().includes(needle))
    })
  }, [sortedDevices, filter, group])

  const reorderMutation = useMutation({
    mutationFn: (deviceIds: string[]) => reorderDevices(deviceIds, csrfToken),
    onMutate: async deviceIds => {
      await client.cancelQueries({ queryKey: devicesKey })
      const previous = client.getQueryData<DevicesResponse>(devicesKey)
      if (previous) {
        const rank = new Map(deviceIds.map((id, idx) => [id, idx]))
        client.setQueryData<DevicesResponse>(devicesKey, {
          ...previous,
          devices: previous.devices.map(d => {
            const nextOrder = rank.get(d.id)
            return nextOrder !== undefined ? { ...d, sort_order: nextOrder } : d
          }),
        })
      }
      return { previous }
    },
    onError: (err, _deviceIds, ctx) => {
      if (ctx?.previous) {
        client.setQueryData(devicesKey, ctx.previous)
      }
      notifications.show({ message: errorText(err), color: 'red' })
    },
  })

  const canDragCards = visibleDevices.length > 1 && !loading && !error

  const {
    orderedItems: displayDevices,
    activeDrag,
    containerProps,
    registerOverlay,
    registerItem,
    wasJustDragging,
  } = useSortableList({
    items: visibleDevices,
    getId: d => d.id,
    disabled: !canDragCards,
    layout: 'grid',
    scrollContainerRef: scrollerRef,
    canSwap: (dragged, target) => {
      const draggedOnline = isOnline(dragged)
      const targetOnline = isOnline(target)
      if (!draggedOnline && targetOnline) {
        return '不能将离线设备拖拽到在线设备前面'
      }
      if (draggedOnline && !targetOnline) {
        return '在线设备始终排在离线设备前面'
      }
      return true
    },
    onCommit: (_nextItems, nextVisibleIds) => {
      const fullIds = sortedDevices.map(d => d.id)
      const mergedIds = mergeVisibleOrder(fullIds, nextVisibleIds)
      reorderMutation.mutate(mergedIds)
    },
    onBlockedDrop: reason => {
      notifications.show({ message: reason, color: 'orange', autoClose: 2200 })
    },
  })

  const showGroup = group === 'all' && allGroups.length > 2
  const onlineCount = devices.filter(isOnline).length
  const sleepingCount = devices.filter(d => d.conn_state === 'sleeping').length
  const runningTaskCount = devices.filter(d => d.task_state === 'running' || d.task_state === 'waiting_user').length

  const fleetStats = useMemo(() => {
    let totalRx = 0
    let totalTx = 0
    let cpuSum = 0
    let cpuCount = 0
    let probeEnabled = 0
    for (const d of devices) {
      if (d.probe?.enabled) probeEnabled++
      const h = hostSnapshots[d.id] ?? d.probe?.latest_host
      if (h) {
        if (typeof h.rx_bps === 'number' && Number.isFinite(h.rx_bps)) totalRx += h.rx_bps
        if (typeof h.tx_bps === 'number' && Number.isFinite(h.tx_bps)) totalTx += h.tx_bps
        if (typeof h.cpu_pct === 'number' && Number.isFinite(h.cpu_pct)) {
          cpuSum += h.cpu_pct
          cpuCount++
        }
      }
    }
    return {
      totalRx,
      totalTx,
      avgCpu: cpuCount > 0 ? cpuSum / cpuCount : null,
      probeEnabled,
    }
  }, [devices, hostSnapshots])

  const onlinePct = devices.length > 0 ? Math.round((onlineCount / devices.length) * 100) : 0
  const bannerTone = devices.length === 0 ? 'is-info' : onlineCount === 0 ? 'is-down' : streamStatus === 'reconnecting' ? 'is-warn' : ''
  const dotTone = devices.length === 0 ? 'is-muted' : onlineCount === 0 ? 'is-down' : streamStatus === 'reconnecting' ? 'is-warn' : ''

  function rememberAnd(device: Device, fn: () => void) {
    if (wasJustDragging()) return
    setLastFocusedDeviceId(device.id)
    fn()
  }

  return (
    <div
      ref={scrollerRef}
      className="h-full overflow-y-auto"
      onScroll={e => setScrollTop(e.currentTarget.scrollTop)}
    >
      <div className="mx-auto max-w-[1480px] px-4 sm:px-7 py-5 sm:py-6 flex flex-col gap-4">
        {/* Maofan Top Header */}
        <div className="flex items-center justify-between gap-3 flex-wrap">
          <div className="flex items-center gap-2.5 flex-wrap">
            <h1 className="m-0 text-[20px] font-bold tracking-[-0.3px]" style={{ color: 'var(--mf-ink)' }}>
              设备仪表盘
            </h1>
            {streamStatus === 'reconnecting' && (
              <MfBadge tone="warn" size="sm">
                <Wifi size={11} /> 实时流重连中
              </MfBadge>
            )}
          </div>

          <div className="flex items-center gap-2 flex-wrap">
            {import.meta.env.DEV && (
              <MfButton
                size="sm"
                onClick={() => {
                  setDevMockEnabled(!devMock)
                  onToggleMock()
                }}
              >
                {devMock ? '关闭 Mock' : '启用 Mock'}
              </MfButton>
            )}
            {freeChatEnabled && (
              <MfButton size="sm" leftIcon={<Bot size={15} />} onClick={onOpenFreeChat}>
                随意闲聊
              </MfButton>
            )}
            <MfButton variant="primary" size="sm" leftIcon={<Plus size={15} />} onClick={onAddDevice}>
              添加设备
            </MfButton>
          </div>
        </div>

        {/* Maofan Status Banner */}
        <div className={`mf-status tabular-nums ${bannerTone}`}>
          <span className="inline-flex items-center gap-2 font-semibold">
            <span className={`mf-pulse-dot ${dotTone}`} />
            {devices.length === 0
              ? '尚未接入设备节点'
              : onlineCount > 0
                ? `集群运行正常 · ${onlineCount}/${devices.length} 台设备在线`
                : `所有节点当前离线（共 ${devices.length} 台）`}
          </span>
          {sleepingCount > 0 && (
            <>
              <span className="w-px h-3.5 bg-current opacity-20" />
              <span>{sleepingCount} 台休眠</span>
            </>
          )}
          <span className="w-px h-3.5 bg-current opacity-20 hidden sm:inline-block" />
          <span className="hidden sm:inline">已启用探针 {fleetStats.probeEnabled} 台</span>
          {runningTaskCount > 0 && (
            <>
              <span className="w-px h-3.5 bg-current opacity-20" />
              <span>{runningTaskCount} 个 AI 任务进行中</span>
            </>
          )}
        </div>

        {/* Maofan 4-Column KPI Metric Cards */}
        <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3.5 tabular-nums">
          <div className="mf-card flex flex-col justify-between min-h-[112px]">
            <div className="flex items-center gap-1.5 text-[13px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
              <Server size={15} style={{ color: 'var(--mf-muted)' }} />
              <span>在线设备</span>
              <span className="ml-auto text-[11px] font-normal" style={{ color: 'var(--mf-muted)' }}>{onlinePct}%</span>
            </div>
            <div className="flex items-baseline gap-1.5 my-1">
              <span className="text-[26px] font-bold leading-none tracking-[-0.5px]" style={{ color: 'var(--mf-ink)' }}>
                {onlineCount}
              </span>
              <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>/ {devices.length} 台</span>
            </div>
            <MfProgress value={onlinePct} tone={onlineCount > 0 ? 'ok' : 'danger'} />
          </div>

          <div className="mf-card flex flex-col justify-between min-h-[112px]">
            <div className="flex items-center gap-1.5 text-[13px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
              <ArrowDown size={15} style={{ color: 'var(--mf-down)' }} />
              <span>集群下行速率</span>
              <span className="ml-auto text-[11px] font-normal" style={{ color: 'var(--mf-muted)' }}>实时</span>
            </div>
            <div className="flex items-baseline gap-1.5 my-1">
              <span className="text-[24px] font-bold leading-none tracking-[-0.5px]" style={{ color: 'var(--mf-down)' }}>
                {formatRateBps(fleetStats.totalRx)}
              </span>
            </div>
            <div className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>汇总全部已开启主机探针节点</div>
          </div>

          <div className="mf-card flex flex-col justify-between min-h-[112px]">
            <div className="flex items-center gap-1.5 text-[13px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
              <ArrowUp size={15} style={{ color: 'var(--mf-up)' }} />
              <span>集群上行速率</span>
              <span className="ml-auto text-[11px] font-normal" style={{ color: 'var(--mf-muted)' }}>实时</span>
            </div>
            <div className="flex items-baseline gap-1.5 my-1">
              <span className="text-[24px] font-bold leading-none tracking-[-0.5px]" style={{ color: 'var(--mf-up)' }}>
                {formatRateBps(fleetStats.totalTx)}
              </span>
            </div>
            <div className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>出站流量总速率</div>
          </div>

          <div className="mf-card flex flex-col justify-between min-h-[112px]">
            <div className="flex items-center gap-1.5 text-[13px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
              {fleetStats.avgCpu !== null ? <Cpu size={15} style={{ color: 'var(--mf-accent)' }} /> : <Activity size={15} style={{ color: 'var(--mf-accent)' }} />}
              <span>平均 CPU 负载</span>
              <span className="ml-auto text-[11px] font-normal" style={{ color: 'var(--mf-muted)' }}>探针</span>
            </div>
            <div className="flex items-baseline gap-1.5 my-1">
              <span className="text-[26px] font-bold leading-none tracking-[-0.5px]" style={{ color: 'var(--mf-ink)' }}>
                {fleetStats.avgCpu !== null ? `${fleetStats.avgCpu.toFixed(1)}` : '—'}
              </span>
              {fleetStats.avgCpu !== null && <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>%</span>}
            </div>
            <MfProgress value={fleetStats.avgCpu ?? 0} tone={(fleetStats.avgCpu ?? 0) > 80 ? 'danger' : 'accent'} />
          </div>
        </div>

        {/* Search & Group Filter Toolbar */}
        <div className="flex items-center justify-between gap-3 flex-wrap">
          <div className="relative flex-1 min-w-[220px] max-w-[380px]">
            <Search size={15} className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2" style={{ color: 'var(--mf-muted)' }} />
            <input
              type="search"
              className="mf-field-input pl-9 pr-8"
              placeholder="搜索设备名称、系统或分组…"
              value={filter}
              onChange={e => setFilter(e.currentTarget.value)}
            />
            {filter && (
              <button
                type="button"
                className="mf-icon-btn sm ghost absolute right-1 top-1/2 -translate-y-1/2"
                aria-label="清除搜索"
                onClick={() => setFilter('')}
              >
                <X size={14} />
              </button>
            )}
          </div>

          {allGroups.length > 2 && (
            <div className="overflow-x-auto max-w-full">
              <MfSegmented
                value={group}
                onChange={setGroup}
                options={allGroups.map(name => ({
                  value: name,
                  label: name === 'all' ? '全部' : name,
                }))}
              />
            </div>
          )}
        </div>

        {loading && (
          <div className="flex justify-center py-12"><MfSpinner size={22} /></div>
        )}

        {error && (
          <div className="mf-card flex flex-col items-center gap-3 py-10 text-center">
            <div className="text-[13.5px] font-medium" role="alert" style={{ color: 'var(--mf-danger-fg)' }}>{error}</div>
            <MfButton size="sm" onClick={onRetry}>重试</MfButton>
          </div>
        )}

        {!loading && !error && devices.length === 0 && (
          <div className="mf-card flex flex-col items-center gap-3 py-12 text-center">
            <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>暂无设备节点</div>
            <div className="text-[12.5px]" style={{ color: 'var(--mf-muted)' }}>配对 Windows、Linux、Android 或添加 SSH 服务器即可开始管理</div>
            <MfButton variant="primary" leftIcon={<Plus size={15} />} onClick={onAddDevice}>添加第一台设备</MfButton>
          </div>
        )}

        {!loading && !error && devices.length > 0 && visibleDevices.length === 0 && (
          <div className="mf-card py-10 text-center text-[13px]" style={{ color: 'var(--mf-muted)' }}>
            没有匹配的设备
          </div>
        )}

        {displayDevices.length > 0 && (
          <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4" {...containerProps}>
            {displayDevices.map(device => (
              <DeviceCard
                key={device.id}
                device={device}
                showGroup={showGroup}
                focused={device.id === lastFocusedId}
                cardRef={registerItem(device.id)}
                draggable={canDragCards}
                isPlaceholder={activeDrag?.id === device.id}
                isBlockedTarget={activeDrag?.blockedTargetId === device.id}
                onOpenDetail={d => rememberAnd(d, () => onOpenDetail(d))}
                onOpenChat={d => rememberAnd(d, () => onOpenChat(d))}
                onOpenProbe={(d, targetId, tab) => rememberAnd(d, () => onOpenProbe(d, targetId, tab))}
              />
            ))}
          </div>
        )}
      </div>

      {activeDrag && createPortal(
        <div
          ref={registerOverlay}
          className="fixed top-0 left-0 z-[1200] pointer-events-none"
          style={{ width: activeDrag.width, willChange: 'transform' }}
        >
          {activeDrag.blockedReason && (
            <div className="absolute left-1/2 -translate-x-1/2 bottom-[calc(100%+8px)] whitespace-nowrap">
              <MfBadge tone="warn">
                <Ban size={12} /> {activeDrag.blockedReason}
              </MfBadge>
            </div>
          )}
          <div
            className="rounded-[18px]"
            style={{
              outline: `2px solid ${activeDrag.blockedReason ? 'var(--mf-warn)' : 'var(--mf-accent)'}`,
            }}
          >
            <DeviceCard
              device={activeDrag.item}
              showGroup={showGroup}
              draggable
              isOverlay
              onOpenDetail={() => {}}
              onOpenChat={() => {}}
              onOpenProbe={() => {}}
            />
          </div>
        </div>,
        document.body,
      )}
    </div>
  )
}
