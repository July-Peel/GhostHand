/**
 * GhostHand 2.0 主工作台外壳：整合 Pin-UI 玻璃顶栏、弹簧左侧 Dock、轻量路由过渡与玻璃态 Ctrl+K 命令面板。
 */
import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Command } from 'cmdk'
import { Bot, LoaderCircle, LogOut, Plus, Search, Settings } from 'lucide-react'
import { api, devicesKey, errorText, FREE_CHAT_ID, sessionKey } from '../api'
import type { Device, Session } from '../api'
import { fetchDevices } from '../services/devices'
import { useCoreEvents, useProbeLiveStream } from '../services/events'
import { isDeviceProbeEligibleClient } from '../services/probes'
import { Connection, DeviceIcon } from '../device-ui'
import { DeviceRail } from '../components/devices/DeviceRail'
import { PinCommandDialog } from '../components/pin-ui/PinCommandDialog'
import { PinPageTransition } from '../components/pin-ui/PinPageTransition'
import type { ThemeMode } from '../components/pin-ui/models'
import {
  deviceChatPath,
  deviceDetailPath,
  deviceMusicPath,
  deviceProbePath,
  deviceTerminalPath,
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
import { MusicPage } from '../pages/Music'
import { SettingsPage } from '../pages/Settings'
import { useDraftsStore } from '../state/drafts'
import { useOverviewStore } from '../state/overview'
import { usePlayerStore } from '../state/player'
import { useProbeStore } from '../state/probeStore'

/**
 * 渲染登录后主工作台框架（顶栏、侧栏导航、主视口与全局命令面板）。
 */
export function WorkspaceShell({
  session,
  brand,
  theme,
  onThemeChange,
  themeButton,
  onPasswordChanged,
}: {
  session: Session
  brand: ReactNode
  theme?: ThemeMode
  onThemeChange?: (next: ThemeMode) => void
  themeButton: ReactNode
  onPasswordChanged: () => void
}) {
  const client = useQueryClient()
  const { route, navigate } = useRouter()
  const [palette, setPalette] = useState(false)
  const [deviceNotice, setDeviceNotice] = useState<string | null>(null)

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

  // 全局快捷命令面板热键（Ctrl+K / Cmd+K）。
  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        setPalette(v => !v)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])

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
    setDeviceNotice(null)
    navigate(to)
  }

  /** 从左侧设备轨道切换设备时尽量保留当前子面板，不支持则平滑回退到详情页并提示原因。 */
  function switchRailDevice(target: Device) {
    setDeviceNotice(null)
    if (route.kind === 'device_chat') {
      goTo(deviceChatPath(target.id))
      return
    }
    if (route.kind === 'device_probe') {
      const check = isDeviceProbeEligibleClient(target)
      if (check.eligible) {
        goTo(deviceProbePath(target.id))
      } else {
        setDeviceNotice(`已切换至「${target.name}」详情页：${check.reason ?? '该设备不支持探针'}。`)
        goTo(deviceDetailPath(target.id))
      }
      return
    }
    if (route.kind === 'device_music') {
      const ok = !target.is_demo && !target.revoked && (target.platform === 'windows' || target.platform === 'android')
      if (ok) {
        goTo(deviceMusicPath(target.id))
      } else {
        setDeviceNotice(`已切换至「${target.name}」详情页：当前设备暂不支持音乐播放与下载。`)
        goTo(deviceDetailPath(target.id))
      }
      return
    }
    if (route.kind === 'device_terminal') {
      if (!target.is_demo) {
        goTo(deviceTerminalPath(target.id))
      } else {
        setDeviceNotice(`已切换至「${target.name}」详情页：模拟设备不支持远程终端。`)
        goTo(deviceDetailPath(target.id))
      }
      return
    }
    goTo(deviceDetailPath(target.id))
  }

  function handleToggleMock() {
    useProbeStore.getState().clearAll()
    void client.invalidateQueries({ queryKey: devicesKey })
  }

  const onlineCount = devices.filter(d => d.conn_state === 'online' || d.conn_state === 'unstable').length
  const routeTransitionKey =
    route.kind === 'settings'
      ? 'settings'
      : activeDeviceId
        ? `${route.kind}:${activeDeviceId}`
        : route.kind

  function renderMainContent(): ReactNode {
    if (route.kind === 'overview') {
      return (
        <OverviewPage
          devices={devices}
          loading={query.isPending}
          error={query.isError ? errorText(query.error) : null}
          onRetry={() => void query.refetch()}
          freeChatEnabled={Boolean(freeChatDevice)}
          onOpenFreeChat={() => goTo('/chat')}
          onAddDevice={() => goTo('/devices/new')}
          onOpenDetail={d => goTo(deviceDetailPath(d.id))}
          onOpenChat={d => goTo(deviceChatPath(d.id))}
          onOpenProbe={(d, targetId) => goTo(
            deviceProbePath(d.id, targetId ? { target: targetId } : undefined),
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
          theme={theme}
          onThemeChange={onThemeChange}
          onPasswordChanged={onPasswordChanged}
          onToggleMock={handleToggleMock}
        />
      )
    }

    if (route.kind === 'free_chat') {
      if (query.isPending) {
        return <div className="centered-state" role="status"><LoaderCircle size={20} className="spin" /> 正在加载对话…</div>
      }
      if (!freeChatDevice) {
        return (
          <RouteError
            title="未开启随意闲聊"
            message="请先在「系统设置 → 模型接口」配置大模型后再使用随意闲聊。"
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
      return <RouteError title="页面不存在" message={`未找到匹配路径：${route.path}`} />
    }

    if (query.isPending) {
      return <div className="centered-state" role="status"><LoaderCircle size={20} className="spin" /> 正在核验设备…</div>
    }
    const targetDevice = devices.find(d => d.id === route.deviceId)
    if (!targetDevice) {
      return (
        <RouteError
          title="设备不存在或已删除"
          message={`未在当前账号下找到设备（ID: ${route.deviceId}）。该设备可能已被删除或链接有误。`}
        />
      )
    }

    switch (route.kind) {
      case 'device':
        return <DevicePage device={targetDevice} devices={devices} session={session} notice={deviceNotice} />
      case 'device_chat':
        return (
          <ChatPage
            device={targetDevice}
            devices={devices}
            commands={commands}
            session={session}
            onBack={() => goTo('/')}
          />
        )
      case 'device_probe':
        return <ProbePage key={targetDevice.id} device={targetDevice} session={session} />
      case 'device_terminal':
        return <TerminalPage device={targetDevice} />
      case 'device_music':
        return <MusicPage key={targetDevice.id} device={targetDevice} session={session} />
    }
  }

  return (
    <div className="workspace workspace-v2">
      <header className="topbar">
        <div className="topbar-brand">
          <button
            type="button"
            className="brand-home-button"
            onClick={() => goTo('/')}
            aria-label="返回 GhostHand 设备总览"
          >
            {brand}
          </button>
          <span className="pin-live-pill">
            <span className={'pin-live-dot' + (onlineCount === 0 ? ' is-idle' : '')} aria-hidden="true" />
            <span>{onlineCount}/{devices.length} 在线</span>
          </span>
        </div>

        <div className="topbar-actions">
          <button
            type="button"
            className="secondary-button topbar-palette-btn"
            onClick={() => setPalette(true)}
            title="快速切换设备与页面"
          >
            <Search size={14} aria-hidden="true" />
            <span>快速切换</span>
            <kbd className="pin-kbd">Ctrl K</kbd>
          </button>
          {freeChatDevice && (
            <button
              type="button"
              className="icon-button"
              aria-label="随意闲聊"
              title="随意闲聊"
              onClick={() => goTo('/chat')}
            >
              <Bot size={17} />
            </button>
          )}
          <button
            type="button"
            className="icon-button"
            aria-label="添加设备"
            title="添加设备"
            onClick={() => goTo('/devices/new')}
          >
            <Plus size={17} />
          </button>
          {isOverview && (
            <button
              type="button"
              className="icon-button"
              aria-label="系统设置"
              title="系统设置"
              onClick={() => goTo(settingsPath('model'))}
            >
              <Settings size={17} />
            </button>
          )}
          {themeButton}
          <span className="user-name" title={session.username}>{session.username}</span>
          <button
            type="button"
            className="icon-button"
            aria-label="退出登录"
            title="退出登录"
            onClick={() => logout.mutate()}
            disabled={logout.isPending}
          >
            <LogOut size={16} />
          </button>
        </div>
      </header>

      {logout.isError && <div className="global-error" role="alert">{errorText(logout.error)}</div>}

      <div className={'workspace-v2-body' + (isOverview ? ' is-overview' : ' is-panel')}>
        {!isOverview && (
          <DeviceRail
            devices={devices}
            activeDeviceId={activeDeviceId}
            settingsActive={route.kind === 'settings'}
            onSelectOverview={() => goTo('/')}
            onSelectDevice={switchRailDevice}
            onSelectSettings={() => goTo(settingsPath('model'))}
          />
        )}
        <main className="workspace-v2-main">
          <PinPageTransition routeKey={routeTransitionKey}>
            {renderMainContent()}
          </PinPageTransition>
        </main>
      </div>

      <PinCommandDialog open={palette} onClose={() => setPalette(false)} title="快速跳转">
        <Command label="搜索设备或页面">
          <div className="command-search">
            <Search size={16} />
            <Command.Input placeholder="输入设备名称、分组或页面…" autoFocus />
          </div>
          <Command.List>
            <Command.Empty>没有匹配项。</Command.Empty>
            <Command.Item value="overview" keywords={['总览', '首页']} onSelect={() => { setPalette(false); goTo('/') }}>
              <span>返回设备总览</span>
            </Command.Item>
            <Command.Item value="add-device" keywords={['添加', '配对', 'ssh']} onSelect={() => { setPalette(false); goTo('/devices/new') }}>
              <span>接入新设备</span>
            </Command.Item>
            <Command.Item value="settings" keywords={['设置', '模型', '音频']} onSelect={() => { setPalette(false); goTo(settingsPath('model')) }}>
              <span>系统设置</span>
            </Command.Item>
            {devices.map(device => (
              <Command.Item
                key={device.id}
                value={device.id}
                keywords={[device.name, device.group, device.os_version]}
                onSelect={() => {
                  setPalette(false)
                  goTo(deviceDetailPath(device.id))
                }}
              >
                <DeviceIcon device={device} />
                <span>{device.name}</span>
                <Connection state={device.conn_state} />
              </Command.Item>
            ))}
          </Command.List>
        </Command>
      </PinCommandDialog>
    </div>
  )
}
