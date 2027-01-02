import { useEffect, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  AlertCircle,
  Bot,
  LayoutGrid,
  LogOut,
  Menu as MenuIcon,
  Palette,
  Plus,
  Search,
  Settings,
  X,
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
  deviceSmsPath,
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
import { SmsPage } from '../pages/Sms'
import { SettingsPage } from '../pages/Settings'
import { useDraftsStore } from '../state/drafts'
import { useOverviewStore } from '../state/overview'
import { usePlayerStore } from '../state/player'
import { useProbeStore } from '../state/probeStore'
import { useMaofanTheme } from '../theme'
import { MfAlert, MfModal, MfSpinner } from '../ui/Primitives'

function useIsCompactViewport(query = '(max-width: 800px)') {
  const [matches, setMatches] = useState(() =>
    typeof window !== 'undefined' ? window.matchMedia(query).matches : false,
  )
  useEffect(() => {
    const mq = window.matchMedia(query)
    const onChange = () => setMatches(mq.matches)
    onChange()
    mq.addEventListener('change', onChange)
    return () => mq.removeEventListener('change', onChange)
  }, [query])
  return matches
}

export function WorkspaceShell({
  session,
  onPasswordChanged,
}: {
  session: Session
  onPasswordChanged: () => void
}) {
  const client = useQueryClient()
  const { route, navigate } = useRouter()
  const { navLayout, showFooter, runtime } = useMaofanTheme()
  const [mobileNavOpened, setMobileNavOpened] = useState(false)
  const [searchOpened, setSearchOpened] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  const [chatHeaderSlot, setChatHeaderSlot] = useState<HTMLDivElement | null>(null)
  const isMobile = useIsCompactViewport('(max-width: 800px)')
  const isCompactSplit = useIsCompactViewport('(max-width: 992px)')

  const [paneState, setPaneState] = useState<{
    deviceId: string
    terminal: boolean
    files: boolean
    split: boolean
  } | null>(null)

  const workspaceRouteDeviceId =
    route.kind === 'device_terminal' || route.kind === 'device_files' ? route.deviceId : ''

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setSearchOpened(v => !v)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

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
    route.kind === 'device_music' ||
    route.kind === 'device_sms'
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
    setMobileNavOpened(false)
    setSearchOpened(false)
    setSearchQuery('')
    navigate(to)
  }

  function handleToggleMock() {
    useProbeStore.getState().clearAll()
    void client.invalidateQueries({ queryKey: devicesKey })
  }

  const onlineCount = devices.filter(d => d.conn_state === 'online' || d.conn_state === 'unstable').length

  const searchItems = useMemo(() => {
    const items: { id: string; label: string; desc: string; icon: ReactNode; right?: ReactNode; to: string }[] = [
      { id: 'overview', label: '设备总览', desc: '仪表盘与全部在线设备', icon: <LayoutGrid size={16} />, to: '/' },
      ...(freeChatDevice ? [{ id: 'free-chat', label: '随意闲聊', desc: freeChatDevice.os_version || '直连大模型', icon: <Bot size={16} />, to: '/chat' }] : []),
      { id: 'pairing', label: '添加设备', desc: '接入 Windows / Linux / Android / SSH', icon: <Plus size={16} />, to: '/devices/new' },
      { id: 'themes', label: '外观与主题包', desc: '切换主题包、导入自定义主题与界面布局', icon: <Palette size={16} />, to: settingsPath('appearance') },
      { id: 'settings', label: '系统设置', desc: '模型、存储、安全、MCP、音频与探针', icon: <Settings size={16} />, to: settingsPath('model') },
      ...devices.map(d => ({
        id: `dev-${d.id}`,
        label: d.name,
        desc: [d.group || '未分组', d.os_version || d.arch].filter(Boolean).join(' · '),
        icon: <DeviceIcon device={d} size="sm" />,
        right: <Connection state={d.conn_state} />,
        to: deviceChatPath(d.id),
      })),
    ]
    const needle = searchQuery.trim().toLowerCase()
    if (!needle) return items
    return items.filter(it => it.label.toLowerCase().includes(needle) || it.desc.toLowerCase().includes(needle))
  }, [devices, freeChatDevice, searchQuery])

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
          onOpenSms={d => goTo(deviceSmsPath(d.id))}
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
        return <div className="flex h-full items-center justify-center"><MfSpinner size={20} /></div>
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
      return <div className="flex h-full items-center justify-center"><MfSpinner size={20} /></div>
    }
    const targetDevice = devices.find(d => d.id === route.deviceId)
    if (!targetDevice) {
      return <RouteError title="设备不存在" message={`ID: ${route.deviceId}`} />
    }

    const sectionMap: Record<'device' | 'device_chat' | 'device_probe' | 'device_terminal' | 'device_files' | 'device_music' | 'device_sms', DeviceSection> = {
      device: 'detail',
      device_chat: 'chat',
      device_probe: 'probe',
      device_terminal: 'terminal',
      device_files: 'files',
      device_music: 'music',
      device_sms: 'sms',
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
            headerSlot={chatHeaderSlot}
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
          <div
            className="flex h-full min-h-0 overflow-hidden"
            style={{ flexDirection: isCompactSplit ? 'column' : 'row' }}
          >
            {mountTerminal && (
              <div
                key="terminal"
                className="flex-1 min-w-0 min-h-0 flex-col"
                style={{
                  display: split || route.kind === 'device_terminal' ? 'flex' : 'none',
                  borderRight: split && !isCompactSplit ? '1px solid var(--mf-border)' : undefined,
                  borderBottom: split && isCompactSplit ? '1px solid var(--mf-border)' : undefined,
                }}
              >
                <TerminalPage
                  key={targetDevice.id}
                  device={targetDevice}
                  splitActive={split}
                  canSplit={filesAllowed}
                  onToggleSplit={toggleWorkspaceSplit}
                />
              </div>
            )}
            {mountFiles && (
              <div
                key="files"
                className="flex-1 min-w-0 min-h-0 flex-col"
                style={{
                  display: split || route.kind === 'device_files' ? 'flex' : 'none',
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
              </div>
            )}
          </div>
        )
        break
      }
      case 'device_music':
        body = <MusicPage key={targetDevice.id} device={targetDevice} session={session} />
        break
      case 'device_sms':
        body = <SmsPage key={targetDevice.id} device={targetDevice} session={session} />
        break
    }

    return (
      <div className="flex flex-col h-full min-h-0">
        <DeviceSubNav device={targetDevice} active={activeSection} chatActionsRef={setChatHeaderSlot} />
        <div className={`flex-1 min-h-0 ${isFullHeightView ? 'overflow-hidden' : 'overflow-y-auto'}`}>
          {body}
        </div>
      </div>
    )
  }

  const showTopNav = !isMobile && navLayout === 'top'

  return (
    <div className={`mf-shell ${showTopNav ? 'flex-col' : ''}`}>
      {/* Desktop Top Horizontal Navigation Mode (Maofan data-nav="top") */}
      {showTopNav && (
        <header
          className="h-[60px] flex-none flex items-center justify-between gap-3 px-6 border-b"
          style={{ background: 'var(--mf-card)', borderColor: 'var(--mf-border)' }}
        >
          <div className="flex items-center gap-4 min-w-0">
            <button type="button" className="border-0 bg-transparent p-0 cursor-pointer" onClick={() => goTo('/')}>
              <Brand />
            </button>
            <nav className="flex items-center gap-1">
              <button type="button" className={`mf-nav-item !w-auto !min-h-[34px] !py-1.5 !px-3 ${isOverview ? 'is-active' : ''}`} onClick={() => goTo('/')}>
                <LayoutGrid size={15} /><span>总览</span>
              </button>
              {freeChatDevice && (
                <button type="button" className={`mf-nav-item !w-auto !min-h-[34px] !py-1.5 !px-3 ${route.kind === 'free_chat' ? 'is-active' : ''}`} onClick={() => goTo('/chat')}>
                  <Bot size={15} /><span>闲聊</span>
                </button>
              )}
              <button type="button" className={`mf-nav-item !w-auto !min-h-[34px] !py-1.5 !px-3 ${route.kind === 'pairing' ? 'is-active' : ''}`} onClick={() => goTo('/devices/new')}>
                <Plus size={15} /><span>添加设备</span>
              </button>
              <button type="button" className={`mf-nav-item !w-auto !min-h-[34px] !py-1.5 !px-3 ${route.kind === 'settings' ? 'is-active' : ''}`} onClick={() => goTo(settingsPath('appearance'))}>
                <Settings size={15} /><span>设置</span>
              </button>
            </nav>
          </div>
          <div className="flex items-center gap-2.5 flex-none">
            <span className="mf-badge ok sm tabular-nums">{onlineCount}/{devices.length} 在线</span>
            <button type="button" className="mf-icon-btn" title="快速搜索 (Ctrl+K)" onClick={() => setSearchOpened(true)}>
              <Search size={15} />
            </button>
            <ColorSchemeToggle />
            <button type="button" className="mf-icon-btn" title="退出登录" disabled={logout.isPending} onClick={() => logout.mutate()}>
              <LogOut size={15} />
            </button>
          </div>
        </header>
      )}

      {/* Desktop Left Collapsible Sidebar */}
      {!isMobile && !showTopNav && (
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
          onSelectSettings={() => goTo(settingsPath('appearance'))}
          onOpenSearch={() => setSearchOpened(true)}
          onLogout={() => logout.mutate()}
          loggingOut={logout.isPending}
        />
      )}

      {/* Main Workspace Column */}
      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">
        {/* Mobile Top Bar */}
        {isMobile && (
          <header
            className="h-[54px] flex-none flex items-center justify-between px-3.5 border-b"
            style={{ background: 'var(--mf-card)', borderColor: 'var(--mf-border)' }}
          >
            <div className="flex items-center gap-2.5">
              <button
                type="button"
                className="mf-icon-btn"
                aria-label="打开导航菜单"
                onClick={() => setMobileNavOpened(true)}
              >
                <MenuIcon size={17} />
              </button>
              <button type="button" className="border-0 bg-transparent p-0 cursor-pointer" onClick={() => goTo('/')}>
                <Brand />
              </button>
            </div>
            <div className="flex items-center gap-2">
              <button type="button" className="mf-icon-btn" aria-label="快速搜索" onClick={() => setSearchOpened(true)}>
                <Search size={16} />
              </button>
              <ColorSchemeToggle />
            </div>
          </header>
        )}

        {/* Anti-lockout safety banner when browsing via /_builtin or ?theme=default */}
        {runtime?.override_active && (
          <div
            className="flex items-center justify-between gap-3 px-4 py-2 text-[12.5px] border-b flex-none"
            style={{ background: 'var(--mf-warn-bg)', color: 'var(--mf-warn-fg)', borderColor: 'var(--mf-border)' }}
          >
            <span>
              当前正处于内置默认主题安全回退模式（全局启用主题：<strong>{runtime.active_theme}</strong>）。
            </span>
            <div className="flex items-center gap-2 flex-none">
              <button
                type="button"
                className="mf-btn xs"
                onClick={() => goTo(settingsPath('appearance'))}
              >
                前往主题管理
              </button>
              <a href="/?theme=active" className="mf-btn xs primary no-underline">
                恢复启用主题
              </a>
            </div>
          </div>
        )}

        {logout.isError && (
          <div className="p-2 flex-none">
            <MfAlert tone="danger" icon={<AlertCircle size={15} />}>{errorText(logout.error)}</MfAlert>
          </div>
        )}

        <main className={`flex-1 min-h-0 ${isFullHeightView || activeDeviceId ? 'overflow-hidden' : 'overflow-y-auto'}`}>
          {renderMainContent()}
        </main>

        {showFooter && !isFullHeightView && (
          <footer
            className="flex-none flex items-center justify-between gap-2 px-6 py-2 text-[11px] border-t"
            style={{ borderColor: 'var(--mf-border)', color: 'var(--mf-muted)', background: 'var(--mf-bg)' }}
          >
            <span>GhostHand 2.10 · {runtime?.manifest.name ?? 'Maofan 猫点饭'}</span>
            <div className="flex items-center gap-3">
              <button
                type="button"
                className="border-0 bg-transparent p-0 text-[11px] cursor-pointer hover:underline"
                style={{ color: 'var(--mf-muted)' }}
                onClick={() => goTo(settingsPath('appearance'))}
              >
                主题管理
              </button>
              <a href="/_recovery" className="hover:underline" style={{ color: 'var(--mf-muted)' }}>
                安全恢复
              </a>
            </div>
          </footer>
        )}
      </div>

      {/* Mobile Slide-Over Navigation Drawer */}
      {isMobile && mobileNavOpened && (
        <div
          className="fixed inset-0 z-[900] flex"
          style={{ background: 'rgba(15, 23, 42, 0.45)', backdropFilter: 'blur(3px)' }}
          onMouseDown={e => { if (e.target === e.currentTarget) setMobileNavOpened(false) }}
        >
          <div className="w-[264px] max-w-[82vw] h-full shadow-xl relative">
            <button
              type="button"
              className="mf-icon-btn sm absolute top-3 right-3 z-10"
              aria-label="关闭导航菜单"
              onClick={() => setMobileNavOpened(false)}
            >
              <X size={15} />
            </button>
            <DeviceRail
              mobile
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
              onSelectSettings={() => goTo(settingsPath('appearance'))}
              onOpenSearch={() => { setMobileNavOpened(false); setSearchOpened(true) }}
              onLogout={() => logout.mutate()}
              loggingOut={logout.isPending}
            />
          </div>
        </div>
      )}

      {/* Command Palette (Ctrl+K) */}
      <MfModal opened={searchOpened} onClose={() => setSearchOpened(false)} title="快速跳转" size="md">
        <div className="flex flex-col gap-3">
          <div className="relative flex items-center">
            <Search size={15} className="absolute left-3" style={{ color: 'var(--mf-muted)' }} />
            <input
              autoFocus
              className="mf-field-input pl-9"
              placeholder="搜索设备、分组或页面…"
              value={searchQuery}
              onChange={e => setSearchQuery(e.currentTarget.value)}
            />
          </div>
          <div className="flex flex-col gap-1 max-h-[340px] overflow-y-auto">
            {searchItems.length === 0 ? (
              <div className="py-8 text-center text-[13px]" style={{ color: 'var(--mf-muted)' }}>没有匹配项</div>
            ) : (
              searchItems.map(item => (
                <button
                  key={item.id}
                  type="button"
                  className="flex items-center justify-between gap-3 w-full px-3 py-2 rounded-[10px] border-0 bg-transparent text-left cursor-pointer hover:bg-[var(--mf-card-subtle)] transition-colors"
                  onClick={() => goTo(item.to)}
                >
                  <div className="flex items-center gap-2.5 min-w-0">
                    <span className="flex-none" style={{ color: 'var(--mf-muted)' }}>{item.icon}</span>
                    <div className="min-w-0">
                      <div className="text-[13.5px] font-medium truncate" style={{ color: 'var(--mf-ink)' }}>{item.label}</div>
                      <div className="text-[11.5px] truncate" style={{ color: 'var(--mf-muted)' }}>{item.desc}</div>
                    </div>
                  </div>
                  {item.right && <div className="flex-none">{item.right}</div>}
                </button>
              ))
            )}
          </div>
        </div>
      </MfModal>
    </div>
  )
}
