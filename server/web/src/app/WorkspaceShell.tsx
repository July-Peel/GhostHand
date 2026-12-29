import { useEffect, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  ActionIcon,
  Alert,
  AppShell,
  Badge,
  Box,
  Burger,
  Button,
  Center,
  Group,
  Kbd,
  Loader,
  Menu,
  Text,
  Tooltip,
  UnstyledButton,
} from '@mantine/core'
import { useDisclosure, useMediaQuery } from '@mantine/hooks'
import { Spotlight, spotlight } from '@mantine/spotlight'
import type { SpotlightActionData } from '@mantine/spotlight'
import {
  AlertCircle,
  Bot,
  LayoutGrid,
  LogOut,
  Plus,
  Search,
  Settings,
  User,
} from 'lucide-react'
import { api, devicesKey, errorText, FREE_CHAT_ID, sessionKey } from '../api'
import type { Device, Session } from '../api'
import { fetchDevices } from '../services/devices'
import { useCoreEvents, useProbeLiveStream } from '../services/events'
import { isDeviceProbeEligibleClient } from '../services/probes'
import { Brand, ColorSchemeToggle } from '../main'
import { Connection, DeviceIcon } from '../device-ui'
import { DeviceRail } from '../components/devices/DeviceRail'
import { DeviceSubNav } from '../components/devices/DeviceSubNav'
import type { DeviceSection } from '../components/devices/DeviceSubNav'
import {
  deviceChatPath,
  deviceDetailPath,
  deviceProbePath,
  settingsPath,
  useRouter,
} from './router'
import { RouteError } from './RouteError'
import { OverviewPage } from '../pages/Overview'
import { DevicePage } from '../pages/Device'
import { PairingPage } from '../pages/Pairing'
import { ChatPage } from '../pages/Chat'
import { ProbePage } from '../pages/Probe'
import { TerminalPage } from '../pages/Terminal'
import { FilesPage } from '../pages/Files'
import { MusicPage } from '../pages/Music'
import { SettingsPage } from '../pages/Settings'
import { useDraftsStore } from '../state/drafts'
import { useOverviewStore } from '../state/overview'
import { usePlayerStore } from '../state/player'
import { useProbeStore } from '../state/probeStore'

export function WorkspaceShell({
  session,
  onPasswordChanged,
}: {
  session: Session
  onPasswordChanged: () => void
}) {
  const client = useQueryClient()
  const { route, navigate } = useRouter()
  const [mobileNavOpened, { toggle: toggleMobileNav, close: closeMobileNav }] = useDisclosure(false)
  const isCompactSplit = useMediaQuery('(max-width: 62em)') ?? false
  const [paneState, setPaneState] = useState<{
    deviceId: string
    terminal: boolean
    files: boolean
    split: boolean
  } | null>(null)

  const workspaceRouteDeviceId =
    route.kind === 'device_terminal' || route.kind === 'device_files' ? route.deviceId : ''

  useEffect(() => {
    if (route.kind === 'device_terminal' || route.kind === 'device_files') {
      const id = route.deviceId
      setPaneState(prev => {
        const base = prev?.deviceId === id
          ? prev
          : { deviceId: id, terminal: false, files: false, split: false }
        const next = {
          ...base,
          terminal: base.terminal || route.kind === 'device_terminal',
          files: base.files || route.kind === 'device_files',
        }
        if (
          prev &&
          prev.deviceId === next.deviceId &&
          prev.terminal === next.terminal &&
          prev.files === next.files &&
          prev.split === next.split
        ) {
          return prev
        }
        return next
      })
    } else {
      setPaneState(prev => (prev === null ? prev : null))
    }
  }, [route.kind, workspaceRouteDeviceId])

  function toggleWorkspaceSplit() {
    if (route.kind !== 'device_terminal' && route.kind !== 'device_files') return
    const id = route.deviceId
    setPaneState(prev => {
      const base = prev?.deviceId === id
        ? prev
        : {
            deviceId: id,
            terminal: route.kind === 'device_terminal',
            files: route.kind === 'device_files',
            split: false,
          }
      const nextSplit = !base.split
      return {
        deviceId: id,
        terminal: base.terminal || nextSplit,
        files: base.files || nextSplit,
        split: nextSplit,
      }
    })
  }

  const query = useQuery({
    queryKey: devicesKey,
    queryFn: ({ signal }) => fetchDevices(signal),
  })

  const devices = query.data?.devices ?? []
  const commands = query.data?.commands ?? []
  const freeChatStatus = query.data?.free_chat
  const freeChatDevice: Device | undefined = freeChatStatus?.enabled
    ? {
        id: FREE_CHAT_ID,
        name: '随意闲聊',
        platform: 'chat',
        arch: '',
        os_version: freeChatStatus.model,
        group: '',
        conn_state: 'offline',
        helper_state: 'none',
        desktop_state: 'headless',
        task_state: freeChatStatus.task_state,
        battery_pct: null,
        charging: null,
        last_seen_at: 0,
        task_protocol: false,
        is_demo: false,
        auto_approve: false,
      }
    : undefined

  const isOverview = route.kind === 'overview'
  const activeDeviceId =
    route.kind === 'device' ||
    route.kind === 'device_chat' ||
    route.kind === 'device_probe' ||
    route.kind === 'device_terminal' ||
    route.kind === 'device_files' ||
    route.kind === 'device_music'
      ? route.deviceId
      : null

  const probeTargetDevice = route.kind === 'device_probe'
    ? devices.find(d => d.id === route.deviceId)
    : undefined
  const probeStreamActive =
    route.kind === 'overview' ||
    (route.kind === 'device_probe' &&
      probeTargetDevice !== undefined &&
      isDeviceProbeEligibleClient(probeTargetDevice).eligible)

  useCoreEvents(true)
  useProbeLiveStream({
    active: probeStreamActive,
    deviceId: route.kind === 'device_probe' ? route.deviceId : undefined,
    devices,
  })

  function clearUserStores() {
    useDraftsStore.getState().clearAll()
    useOverviewStore.getState().reset()
    usePlayerStore.getState().clearAll()
    useProbeStore.getState().clearAll()
  }

  const logout = useMutation({
    mutationFn: () => api.logout(session.csrf_token),
    onSuccess: () => {
      clearUserStores()
      client.setQueryData(sessionKey, null)
      client.removeQueries({ predicate: q => q.queryKey[0] !== sessionKey[0] })
      navigate('/', { replace: true })
    },
  })

  function goTo(to: string) {
    closeMobileNav()
    navigate(to)
  }

  function handleToggleMock() {
    useProbeStore.getState().clearAll()
    void client.invalidateQueries({ queryKey: devicesKey })
  }

  const onlineCount = devices.filter(d => d.conn_state === 'online' || d.conn_state === 'unstable').length

  const spotlightActions = useMemo<SpotlightActionData[]>(() => {
    const base: SpotlightActionData[] = [
      {
        id: 'nav-overview',
        label: '设备总览',
        description: '查看所有在线设备与状态',
        leftSection: <LayoutGrid size={16} />,
        onClick: () => goTo('/'),
      },
      {
        id: 'nav-add',
        label: '添加设备',
        description: '接入 Windows / Linux / Android / SSH',
        leftSection: <Plus size={16} />,
        onClick: () => goTo('/devices/new'),
      },
      {
        id: 'nav-settings',
        label: '系统设置',
        description: '模型、存储、安全、MCP、音频与探针',
        leftSection: <Settings size={16} />,
        onClick: () => goTo(settingsPath('model')),
      },
    ]
    if (freeChatDevice) {
      base.splice(1, 0, {
        id: 'nav-free-chat',
        label: '随意闲聊',
        description: freeChatDevice.os_version || '直连大模型',
        leftSection: <Bot size={16} />,
        onClick: () => goTo('/chat'),
      })
    }
    for (const d of devices) {
      base.push({
        id: `dev-${d.id}`,
        label: d.name,
        description: [d.group || '未分组', d.os_version || d.arch].filter(Boolean).join(' · '),
        leftSection: <DeviceIcon device={d} size="sm" />,
        rightSection: <Connection state={d.conn_state} />,
        onClick: () => goTo(deviceChatPath(d.id)),
      })
    }
    return base
  }, [devices, freeChatDevice])

  const isFullHeightView =
    route.kind === 'device_chat' ||
    route.kind === 'free_chat' ||
    route.kind === 'device_terminal' ||
    route.kind === 'device_files'

  function renderMainContent(): ReactNode {
    if (route.kind === 'overview') {
      return (
        <OverviewPage
          devices={devices}
          csrfToken={session.csrf_token}
          loading={query.isPending}
          error={query.isError ? errorText(query.error) : null}
          onRetry={() => void query.refetch()}
          freeChatEnabled={Boolean(freeChatDevice)}
          onOpenFreeChat={() => goTo('/chat')}
          onAddDevice={() => goTo('/devices/new')}
          onOpenDetail={d => goTo(deviceDetailPath(d.id))}
          onOpenChat={d => goTo(deviceChatPath(d.id))}
          onOpenProbe={(d, targetId, tab) => goTo(
            deviceProbePath(d.id, {
              ...(tab ? { tab } : {}),
              ...(targetId ? { target: targetId } : {}),
            }),
          )}
          onToggleMock={handleToggleMock}
        />
      )
    }

    if (route.kind === 'pairing') {
      return <PairingPage session={session} devices={devices} />
    }

    if (route.kind === 'settings') {
      return (
        <SettingsPage
          section={route.section}
          session={session}
          onPasswordChanged={onPasswordChanged}
          onToggleMock={handleToggleMock}
        />
      )
    }

    if (route.kind === 'free_chat') {
      if (query.isPending) {
        return <Center h="100%"><Loader size="sm" /></Center>
      }
      if (!freeChatDevice) {
        return (
          <RouteError
            title="未开启随意闲聊"
            message="请先在系统设置中配置模型接口。"
            actionLabel="前往模型设置"
            actionPath={settingsPath('model')}
          />
        )
      }
      return (
        <ChatPage
          device={freeChatDevice}
          devices={devices}
          commands={commands}
          session={session}
          onBack={() => goTo('/')}
        />
      )
    }

    if (route.kind === 'not_found') {
      return <RouteError title="页面不存在" message={route.path} />
    }

    if (query.isPending) {
      return <Center h="100%"><Loader size="sm" /></Center>
    }
    const targetDevice = devices.find(d => d.id === route.deviceId)
    if (!targetDevice) {
      return <RouteError title="设备不存在" message={`ID: ${route.deviceId}`} />
    }

    const sectionMap: Record<'device' | 'device_chat' | 'device_probe' | 'device_terminal' | 'device_files' | 'device_music', DeviceSection> = {
      device: 'detail',
      device_chat: 'chat',
      device_probe: 'probe',
      device_terminal: 'terminal',
      device_files: 'files',
      device_music: 'music',
    }
    const activeSection = sectionMap[route.kind]

    let body: ReactNode
    switch (route.kind) {
      case 'device':
        body = <DevicePage device={targetDevice} devices={devices} session={session} />
        break
      case 'device_chat':
        body = (
          <ChatPage
            device={targetDevice}
            devices={devices}
            commands={commands}
            session={session}
            onBack={() => goTo('/')}
          />
        )
        break
      case 'device_probe':
        body = <ProbePage key={targetDevice.id} device={targetDevice} session={session} />
        break
      case 'device_terminal':
      case 'device_files': {
        const terminalAllowed = !targetDevice.is_demo
        const filesAllowed = !targetDevice.is_demo && !targetDevice.revoked && targetDevice.platform !== 'chat'
        const same = paneState?.deviceId === targetDevice.id ? paneState : null
        const split = Boolean(same?.split && terminalAllowed && filesAllowed)
        const mountTerminal = route.kind === 'device_terminal' || split || Boolean(same?.terminal)
        const mountFiles = route.kind === 'device_files' || split || Boolean(same?.files)
        body = (
          <Box
            style={{
              display: 'flex',
              flexDirection: isCompactSplit ? 'column' : 'row',
              height: '100%',
              minHeight: 0,
              overflow: 'hidden',
            }}
          >
            {mountTerminal && (
              <Box
                key="terminal"
                style={{
                  display: split || route.kind === 'device_terminal' ? 'flex' : 'none',
                  flexDirection: 'column',
                  flex: 1,
                  minWidth: 0,
                  minHeight: 0,
                  borderRight: split && !isCompactSplit ? '1px solid var(--mantine-color-default-border)' : undefined,
                  borderBottom: split && isCompactSplit ? '1px solid var(--mantine-color-default-border)' : undefined,
                }}
              >
                <TerminalPage
                  key={targetDevice.id}
                  device={targetDevice}
                  splitActive={split}
                  canSplit={filesAllowed}
                  onToggleSplit={toggleWorkspaceSplit}
                />
              </Box>
            )}
            {mountFiles && (
              <Box
                key="files"
                style={{
                  display: split || route.kind === 'device_files' ? 'flex' : 'none',
                  flexDirection: 'column',
                  flex: 1,
                  minWidth: 0,
                  minHeight: 0,
                }}
              >
                <FilesPage
                  key={targetDevice.id}
                  device={targetDevice}
                  session={session}
                  splitActive={split}
                  canSplit={terminalAllowed}
                  onToggleSplit={toggleWorkspaceSplit}
                />
              </Box>
            )}
          </Box>
        )
        break
      }
      case 'device_music':
        body = <MusicPage key={targetDevice.id} device={targetDevice} session={session} />
        break
    }

    return (
      <Box style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}>
        <DeviceSubNav device={targetDevice} active={activeSection} />
        <Box style={{ flex: 1, minHeight: 0, overflow: isFullHeightView ? 'hidden' : 'auto' }}>
          {body}
        </Box>
      </Box>
    )
  }

  return (
    <>
      <AppShell
        header={{ height: 56 }}
        navbar={{
          width: 248,
          breakpoint: 'sm',
          collapsed: { desktop: isOverview, mobile: !mobileNavOpened },
        }}
        padding={0}
      >
        <AppShell.Header>
          <Group h="100%" px="md" justify="space-between" wrap="nowrap">
            <Group gap="sm" wrap="nowrap">
              <Burger
                opened={mobileNavOpened}
                onClick={toggleMobileNav}
                hiddenFrom="sm"
                size="sm"
                aria-label="导航菜单"
              />
              <UnstyledButton onClick={() => goTo('/')} aria-label="返回设备总览">
                <Brand />
              </UnstyledButton>
              <Badge
                size="sm"
                variant="dot"
                color={onlineCount > 0 ? 'teal' : 'gray'}
                visibleFrom="xs"
                className="tabular-nums"
              >
                {onlineCount}/{devices.length} 在线
              </Badge>
            </Group>

            <Group gap="xs" wrap="nowrap">
              <Button
                variant="default"
                size="xs"
                radius="md"
                visibleFrom="sm"
                leftSection={<Search size={14} />}
                rightSection={<Kbd size="xs">Ctrl K</Kbd>}
                onClick={() => spotlight.open()}
                fw={400}
                c="dimmed"
              >
                快速跳转
              </Button>
              <ActionIcon
                variant="subtle"
                color="gray"
                size="lg"
                hiddenFrom="sm"
                aria-label="搜索"
                onClick={() => spotlight.open()}
              >
                <Search size={18} />
              </ActionIcon>

              {freeChatDevice && (
                <Tooltip label="随意闲聊">
                  <ActionIcon
                    variant={route.kind === 'free_chat' ? 'light' : 'subtle'}
                    color={route.kind === 'free_chat' ? 'indigo' : 'gray'}
                    size="lg"
                    visibleFrom="sm"
                    aria-label="随意闲聊"
                    onClick={() => goTo('/chat')}
                  >
                    <Bot size={18} />
                  </ActionIcon>
                </Tooltip>
              )}

              <Tooltip label="添加设备">
                <ActionIcon
                  variant={route.kind === 'pairing' ? 'light' : 'subtle'}
                  color={route.kind === 'pairing' ? 'indigo' : 'gray'}
                  size="lg"
                  visibleFrom="sm"
                  aria-label="添加设备"
                  onClick={() => goTo('/devices/new')}
                >
                  <Plus size={18} />
                </ActionIcon>
              </Tooltip>

              {isOverview && (
                <Tooltip label="系统设置">
                  <ActionIcon
                    variant="subtle"
                    color="gray"
                    size="lg"
                    visibleFrom="sm"
                    aria-label="系统设置"
                    onClick={() => goTo(settingsPath('model'))}
                  >
                    <Settings size={18} />
                  </ActionIcon>
                </Tooltip>
              )}

              <ColorSchemeToggle />

              <Menu position="bottom-end" width={180}>
                <Menu.Target>
                  <Button
                    variant="subtle"
                    color="gray"
                    size="xs"
                    px="xs"
                    aria-label="管理菜单"
                    leftSection={<User size={15} />}
                  >
                    <Text size="xs" fw={500} truncate maw={88} visibleFrom="xs">
                      管理
                    </Text>
                  </Button>
                </Menu.Target>
                <Menu.Dropdown>
                  <Menu.Item leftSection={<User size={14} />} onClick={() => goTo(settingsPath('security'))}>
                    安全与外观
                  </Menu.Item>
                  <Menu.Item leftSection={<Settings size={14} />} onClick={() => goTo(settingsPath('model'))}>
                    系统设置
                  </Menu.Item>
                  <Menu.Divider />
                  <Menu.Item
                    color="red"
                    leftSection={<LogOut size={14} />}
                    disabled={logout.isPending}
                    onClick={() => logout.mutate()}
                  >
                    退出登录
                  </Menu.Item>
                </Menu.Dropdown>
              </Menu>
            </Group>
          </Group>
        </AppShell.Header>

        <AppShell.Navbar>
          <DeviceRail
            devices={devices}
            activeDeviceId={activeDeviceId}
            isOverview={isOverview}
            isFreeChat={route.kind === 'free_chat'}
            isPairing={route.kind === 'pairing'}
            settingsActive={route.kind === 'settings'}
            freeChatEnabled={Boolean(freeChatDevice)}
            onSelectOverview={() => goTo('/')}
            onSelectFreeChat={() => goTo('/chat')}
            onSelectDevice={d => goTo(deviceChatPath(d.id))}
            onSelectPairing={() => goTo('/devices/new')}
            onSelectSettings={() => goTo(settingsPath('model'))}
          />
        </AppShell.Navbar>

        <AppShell.Main
          style={{
            height: '100dvh',
            display: 'flex',
            flexDirection: 'column',
            overflow: 'hidden',
          }}
        >
          {logout.isError && (
            <Alert color="red" icon={<AlertCircle size={16} />} radius={0}>
              {errorText(logout.error)}
            </Alert>
          )}
          <Box
            style={{
              flex: 1,
              minHeight: 0,
              overflow: isFullHeightView || activeDeviceId ? 'hidden' : 'auto',
            }}
          >
            {renderMainContent()}
          </Box>
        </AppShell.Main>
      </AppShell>

      <Spotlight
        actions={spotlightActions}
        nothingFound="没有匹配项"
        highlightQuery
        shortcut={['mod + K']}
        searchProps={{
          leftSection: <Search size={16} />,
          placeholder: '搜索设备、分组或页面…',
        }}
      />
    </>
  )
}
