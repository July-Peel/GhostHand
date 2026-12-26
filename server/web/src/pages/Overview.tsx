import { useEffect, useLayoutEffect, useMemo, useRef } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import {
  ActionIcon,
  Badge,
  Box,
  Button,
  Center,
  Container,
  Group,
  Loader,
  Paper,
  Portal,
  SegmentedControl,
  SimpleGrid,
  Stack,
  Text,
  TextInput,
  Title,
  Transition,
} from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { Ban, Bot, Plus, Search, Wifi, X } from 'lucide-react'
import { devicesKey, errorText } from '../api'
import type { Device, DevicesResponse } from '../api'
import { DeviceCard } from '../components/devices/DeviceCard'
import { useSortableList } from '../components/common/useSortableList'
import { reorderDevices } from '../services/devices'
import { useOverviewStore } from '../state/overview'
import { useProbeStore } from '../state/probeStore'
import { isDevMockEnabled, setDevMockEnabled } from '../mocks/probes'

function isOnline(device: Device) {
  return device.conn_state === 'online' || device.conn_state === 'unstable'
}

function defaultTieBreak(device: Device) {
  if (isOnline(device)) return device.ssh_managed ? 1 : 0
  return device.ssh_managed ? 2 : 3
}

function sortOverviewDevices(devices: Device[]): Device[] {
  return [...devices].sort((a, b) => {
    // Online devices always stay ahead of offline/sleeping devices.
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

/** Merge a reordered visible subset back into the full device order without disturbing hidden items. */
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

  function rememberAnd(device: Device, fn: () => void) {
    if (wasJustDragging()) return
    setLastFocusedDeviceId(device.id)
    fn()
  }

  return (
    <Box
      ref={scrollerRef}
      h="100%"
      style={{ overflowY: 'auto' }}
      onScroll={e => setScrollTop(e.currentTarget.scrollTop)}
    >
      <Container size="xl" py={{ base: 'md', sm: 'lg' }} px={{ base: 'sm', sm: 'md' }}>
        <Stack gap="md">
          <Group justify="space-between" align="center" wrap="wrap" gap="sm">
            <Group gap="xs" align="center" wrap="wrap">
              <Title order={3}>设备</Title>
              <Badge variant="light" color="teal" className="tabular-nums">
                {onlineCount}/{devices.length} 在线
              </Badge>
              {sleepingCount > 0 && (
                <Badge variant="light" color="blue" className="tabular-nums">
                  {sleepingCount} 休眠
                </Badge>
              )}
              {streamStatus === 'reconnecting' && (
                <Badge variant="light" color="yellow" leftSection={<Wifi size={11} />}>
                  重连中
                </Badge>
              )}
            </Group>

            <Group gap="xs">
              {import.meta.env.DEV && (
                <Button
                  variant="default"
                  size="xs"
                  onClick={() => {
                    setDevMockEnabled(!devMock)
                    onToggleMock()
                  }}
                >
                  {devMock ? '关闭 Mock' : '启用 Mock'}
                </Button>
              )}
              {freeChatEnabled && (
                <Button variant="light" size="sm" leftSection={<Bot size={15} />} onClick={onOpenFreeChat}>
                  随意闲聊
                </Button>
              )}
              <Button size="sm" leftSection={<Plus size={15} />} onClick={onAddDevice}>
                添加设备
              </Button>
            </Group>
          </Group>

          <Group gap="sm" wrap="wrap" align="center">
            <TextInput
              placeholder="搜索设备、系统或分组…"
              leftSection={<Search size={15} />}
              rightSection={
                filter ? (
                  <ActionIcon variant="subtle" color="gray" size="sm" aria-label="清除搜索" onClick={() => setFilter('')}>
                    <X size={14} />
                  </ActionIcon>
                ) : null
              }
              value={filter}
              onChange={e => setFilter(e.currentTarget.value)}
              style={{ flex: '1 1 240px', maxWidth: 380 }}
            />

            {allGroups.length > 2 && (
              <Box style={{ overflowX: 'auto', maxWidth: '100%' }}>
                <SegmentedControl
                  size="xs"
                  value={group}
                  onChange={setGroup}
                  data={allGroups.map(name => ({
                    value: name,
                    label: name === 'all' ? '全部' : name,
                  }))}
                />
              </Box>
            )}
          </Group>

          {loading && (
            <Center py="xl">
              <Loader size="sm" />
            </Center>
          )}

          {error && (
            <Center py="xl">
              <Stack align="center" gap="xs">
                <Text c="red" size="sm" role="alert">{error}</Text>
                <Button variant="default" size="xs" onClick={onRetry}>重试</Button>
              </Stack>
            </Center>
          )}

          {!loading && !error && devices.length === 0 && (
            <Center py="xl">
              <Stack align="center" gap="sm">
                <Text c="dimmed" size="sm">暂无设备</Text>
                <Button leftSection={<Plus size={15} />} onClick={onAddDevice}>添加设备</Button>
              </Stack>
            </Center>
          )}

          {!loading && !error && devices.length > 0 && visibleDevices.length === 0 && (
            <Center py="xl">
              <Text c="dimmed" size="sm">没有匹配的设备</Text>
            </Center>
          )}

          {displayDevices.length > 0 && (
            <SimpleGrid cols={{ base: 1, sm: 2, lg: 3 }} spacing="md" {...containerProps}>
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
            </SimpleGrid>
          )}
        </Stack>
      </Container>

      <Portal>
        <Transition mounted={Boolean(activeDrag)} transition="pop" duration={150} exitDuration={0}>
          {transitionStyles =>
            activeDrag ? (
              <Box
                ref={registerOverlay}
                pos="fixed"
                top={0}
                left={0}
                w={activeDrag.width}
                style={{ zIndex: 1200, pointerEvents: 'none', willChange: 'transform' }}
              >
                <Transition mounted={Boolean(activeDrag.blockedReason)} transition="slide-down" duration={150}>
                  {badgeStyles => (
                    <Box
                      pos="absolute"
                      left="50%"
                      style={{
                        ...badgeStyles,
                        bottom: 'calc(100% + 8px)',
                        transform: `${badgeStyles.transform ?? ''} translateX(-50%)`.trim(),
                        whiteSpace: 'nowrap',
                      }}
                    >
                      <Badge
                        size="sm"
                        color="orange"
                        variant="filled"
                        radius="xl"
                        leftSection={<Ban size={12} />}
                        style={{ boxShadow: 'var(--mantine-shadow-md)' }}
                      >
                        {activeDrag.blockedReason}
                      </Badge>
                    </Box>
                  )}
                </Transition>
                <Paper
                  radius="md"
                  shadow="xl"
                  bd={
                    activeDrag.blockedReason
                      ? '2px solid var(--mantine-color-orange-6)'
                      : '2px solid var(--mantine-color-indigo-5)'
                  }
                  style={transitionStyles}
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
                </Paper>
              </Box>
            ) : <Box />
          }
        </Transition>
      </Portal>
    </Box>
  )
}
