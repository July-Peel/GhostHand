import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Command } from 'cmdk'
import { Bot, LoaderCircle, LogOut, Plus, Search, Settings } from 'lucide-react'
import { api, devicesKey, errorText, FREE_CHAT_ID, sessionKey } from '../api'
import type { Device, Session } from '../api'
import { fetchDevices } from '../services/devices'
import { useCoreEvents, useProbeLiveStream } from '../services/events'
import { isDeviceProbeEligibleClient } from '../services/probes'
import { Connection, DeviceIcon, Panel } from '../device-ui'
import { DeviceRail } from '../components/devices/DeviceRail'
import { LiquidLayer } from '../motion/LiquidLayer'
import { SharedIcon } from '../motion/SharedIcon'
import { cancelLiquidTransition, commitLiquidTransition, prepareLiquidTransition, useMotionCoordinator } from '../motion/coordinator'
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

export function WorkspaceShell({
  session,
  brand,
  themeButton,
  onPasswordChanged,
}: {
  session: Session
  brand: ReactNode
  themeButton: ReactNode
  onPasswordChanged: () => void
}) {
  const client = useQueryClient()
  const { route, navigate } = useRouter()
  const [palette, setPalette] = useState(false)
  const [deviceNotice, setDeviceNotice] = useState<string | null>(null)
  const prevRouteKind = useRef(route.kind)
  const fadeFallback = useMotionCoordinator(s => s.fadeFallback)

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

  // Shared core events + scoped single probe SSE (never per-card, closes outside Overview/Probe, gated for ineligible devices).
  useCoreEvents(true)
  useProbeLiveStream({
    active: probeStreamActive,
    deviceId: route.kind === 'device_probe' ? route.deviceId : undefined,
    devices,
  })

  // Commit pending FLIP liquid animation after target layout mounts.
  useLayoutEffect(() => {
    if (prevRouteKind.current !== route.kind) {
      prevRouteKind.current = route.kind
      commitLiquidTransition()
    }
  }, [route.kind])

  // Cancel active animations if device list changes mid-flight (Stage 2 B03 #4).
  useEffect(() => {
    cancelLiquidTransition()
  }, [devices.length])

  // Keyboard command palette (Ctrl+K / Cmd+K).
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
    cancelLiquidTransition()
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

  function goWithTransition(to: string, primaryKey: string | null) {
    setDeviceNotice(null)
    if (to === '/') {
      if (!isOverview) prepareLiquidTransition('expand', primaryKey)
    } else if (isOverview) {
      prepareLiquidTransition('collapse', primaryKey)
    } else {
      prepareLiquidTransition('panel', null)
    }
    navigate(to)
  }

  /** Switch device from left rail preserving panel when supported, else fall back to detail + reason. */
  function switchRailDevice(target: Device) {
    setDeviceNotice(null)
    if (route.kind === 'device_chat') {
      goWithTransition(deviceChatPath(target.id), `device/${target.id}`)
      return
    }
    if (route.kind === 'device_probe') {
      const check = isDeviceProbeEligibleClient(target)
      if (check.eligible) {
        goWithTransition(deviceProbePath(target.id), `device/${target.id}`)
      } else {
        setDeviceNotice(`已切换至「${target.name}」详情页：${check.reason ?? '该设备不支持探针'}。`)
        goWithTransition(deviceDetailPath(target.id), `device/${target.id}`)
      }
      return
    }
    if (route.kind === 'device_music') {
      const ok = !target.is_demo && !target.revoked && (target.platform === 'windows' || target.platform === 'android')
      if (ok) {
        goWithTransition(deviceMusicPath(target.id), `device/${target.id}`)
      } else {
        setDeviceNotice(`已切换至「${target.name}」详情页：当前设备暂不支持音乐播放与下载。`)
        goWithTransition(deviceDetailPath(target.id), `device/${target.id}`)
      }
      return
    }
    if (route.kind === 'device_terminal') {
      if (!target.is_demo) {
        goWithTransition(deviceTerminalPath(target.id), `device/${target.id}`)
      } else {
        setDeviceNotice(`已切换至「${target.name}」详情页：模拟设备不支持远程终端。`)
        goWithTransition(deviceDetailPath(target.id), `device/${target.id}`)
      }
      return
    }
    goWithTransition(deviceDetailPath(target.id), `device/${target.id}`)
  }

  function handleToggleMock() {
    useProbeStore.getState().clearAll()
    void client.invalidateQueries({ queryKey: devicesKey })
  }

  const onlineCount = devices.filter(d => d.conn_state === 'online' || d.conn_state === 'unstable').length

  function renderMainContent(): ReactNode {
    if (route.kind === 'overview') {
      return (
        <OverviewPage
          devices={devices}
          loading={query.isPending}
          error={query.isError ? errorText(query.error) : null}
          onRetry={() => void query.refetch()}
          freeChatEnabled={Boolean(freeChatDevice)}
          onOpenFreeChat={() => goWithTransition('/chat', null)}
          onAddDevice={() => goWithTransition('/devices/new', null)}
          onOpenDetail={d => goWithTransition(deviceDetailPath(d.id), `device/${d.id}`)}
          onOpenChat={d => goWithTransition(deviceChatPath(d.id), `device/${d.id}`)}
          onOpenProbe={(d, targetId) => goWithTransition(
            deviceProbePath(d.id, targetId ? { target: targetId } : undefined),
            `device/${d.id}`,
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
          onBack={() => goWithTransition('/', null)}
        />
      )
    }

    if (route.kind === 'not_found') {
      return <RouteError title="页面不存在" message={`未找到匹配路径：${route.path}`} />
    }

    // Device-scoped routes: verify device exists; NEVER silently open the first device (Stage 2 §1).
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
            onBack={() => goWithTransition('/', `device/${targetDevice.id}`)}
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
            onClick={() => goWithTransition('/', activeDeviceId ? `device/${activeDeviceId}` : null)}
            aria-label="返回 GhostHand 设备总览"
          >
            {brand}
          </button>
          <span className="app-section">
            {onlineCount}/{devices.length} 在线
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
            <kbd>Ctrl K</kbd>
          </button>
          {freeChatDevice && (
            <button
              type="button"
              className="icon-button"
              aria-label="随意闲聊"
              title="随意闲聊"
              onClick={() => goWithTransition('/chat', null)}
            >
              <Bot size={18} />
            </button>
          )}
          <button
            type="button"
            className="icon-button"
            aria-label="添加设备"
            title="添加设备"
            onClick={() => goWithTransition('/devices/new', null)}
          >
            <Plus size={18} />
          </button>
          {isOverview && (
            <button
              type="button"
              className="icon-button"
              aria-label="系统设置"
              title="系统设置"
              onClick={() => goWithTransition(settingsPath('model'), 'settings')}
            >
              <SharedIcon
                anchorKey="settings"
                platform="settings"
                label="系统设置"
                color="#4f46e5"
                className="topbar-settings-anchor"
              >
                <Settings size={18} />
              </SharedIcon>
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
            <LogOut size={17} />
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
            onSelectOverview={() => goWithTransition('/', activeDeviceId ? `device/${activeDeviceId}` : 'settings')}
            onSelectDevice={switchRailDevice}
            onSelectSettings={() => goWithTransition(settingsPath('model'), 'settings')}
          />
        )}
        <main className={'workspace-v2-main' + (fadeFallback ? ' is-panel-transition' : '')}>
          {renderMainContent()}
        </main>
      </div>

      <LiquidLayer />

      {palette && (
        <Panel title="快速跳转" className="command-panel" close={() => setPalette(false)}>
          <Command label="搜索设备或页面">
            <div className="command-search">
              <Search size={18} />
              <Command.Input placeholder="输入设备名称、分组或页面…" autoFocus />
            </div>
            <Command.List>
              <Command.Empty>没有匹配项。</Command.Empty>
              <Command.Item value="overview" keywords={['总览', '首页']} onSelect={() => { setPalette(false); goWithTransition('/', null) }}>
                <span>返回设备总览</span>
              </Command.Item>
              <Command.Item value="add-device" keywords={['添加', '配对', 'ssh']} onSelect={() => { setPalette(false); goWithTransition('/devices/new', null) }}>
                <span>接入新设备</span>
              </Command.Item>
              <Command.Item value="settings" keywords={['设置', '模型', '音频']} onSelect={() => { setPalette(false); goWithTransition(settingsPath('model'), 'settings') }}>
                <span>系统设置</span>
              </Command.Item>
              {devices.map(device => (
                <Command.Item
                  key={device.id}
                  value={device.id}
                  keywords={[device.name, device.group, device.os_version]}
                  onSelect={() => {
                    setPalette(false)
                    goWithTransition(deviceDetailPath(device.id), `device/${device.id}`)
                  }}
                >
                  <DeviceIcon device={device} />
                  <span>{device.name}</span>
                  <Connection state={device.conn_state} />
                </Command.Item>
              ))}
            </Command.List>
          </Command>
        </Panel>
      )}
    </div>
  )
}
