import type { Ref } from 'react'
import { Activity, FolderOpen, Info, Mail, MessageSquare, Music2, Terminal } from 'lucide-react'
import type { Device } from '../../api'
import { isDeviceProbeEligibleClient } from '../../services/probes'
import {
  deviceChatPath,
  deviceDetailPath,
  deviceFilesPath,
  deviceMusicPath,
  deviceProbePath,
  deviceSmsPath,
  deviceTerminalPath,
  useRouter,
} from '../../app/router'
import type { ParsedRoute } from '../../app/router'
import { DeviceIdentity } from './DeviceIdentity'
import { Connection } from '../../device-ui'

export type DeviceSection = 'chat' | 'probe' | 'music' | 'terminal' | 'files' | 'detail' | 'sms'

const VALID_PROBE_WINDOWS = new Set(['5m', '1h', '6h', '24h', '7d', '30d'])

export function routeToDeviceSection(route: ParsedRoute): DeviceSection | null {
  switch (route.kind) {
    case 'device': return 'detail'
    case 'device_chat': return 'chat'
    case 'device_probe': return 'probe'
    case 'device_terminal': return 'terminal'
    case 'device_files': return 'files'
    case 'device_music': return 'music'
    case 'device_sms': return 'sms'
    default: return null
  }
}

export function getDeviceSectionCapabilities(device: Device) {
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  return {
    online,
    probe: isDeviceProbeEligibleClient(device).eligible,
    music: !device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'android'),
    terminal: !device.is_demo,
    files: !device.is_demo && !device.revoked && device.platform !== 'chat',
    sms: !device.is_demo && !device.revoked && device.platform === 'android',
  }
}

export function isDeviceSectionNavigable(device: Device, section: DeviceSection): boolean {
  const cap = getDeviceSectionCapabilities(device)
  switch (section) {
    case 'chat': return true
    case 'detail': return true
    case 'probe': return cap.probe
    case 'music': return cap.music
    case 'terminal': return cap.terminal && cap.online
    case 'files': return cap.files && cap.online
    case 'sms': return cap.sms && cap.online
  }
}

export function deviceSectionPath(device: Device, section: DeviceSection, currentSearch?: string): string {
  switch (section) {
    case 'chat':
      return deviceChatPath(device.id)
    case 'probe': {
      if (currentSearch) {
        const params = new URLSearchParams(currentSearch)
        const rawTab = params.get('tab')
        const tab = rawTab === 'host' || rawTab === 'latency' ? rawTab : undefined
        const rawWindow = params.get('window')
        const win = rawWindow && VALID_PROBE_WINDOWS.has(rawWindow) ? rawWindow : undefined
        if (tab || win) {
          return deviceProbePath(device.id, { tab, window: win })
        }
      }
      return deviceProbePath(device.id)
    }
    case 'music':
      return deviceMusicPath(device.id)
    case 'terminal':
      return deviceTerminalPath(device.id, device.platform === 'windows' ? 'powershell' : 'sh')
    case 'files':
      return deviceFilesPath(device.id)
    case 'detail':
      return deviceDetailPath(device.id)
    case 'sms':
      return deviceSmsPath(device.id)
  }
}

export function resolveDeviceSwitchPath(
  device: Device,
  currentSection: DeviceSection | null,
  currentSearch?: string,
): string {
  if (currentSection && isDeviceSectionNavigable(device, currentSection)) {
    return deviceSectionPath(device, currentSection, currentSearch)
  }
  return deviceChatPath(device.id)
}

export function DeviceSubNav({
  device,
  active,
  chatActionsRef,
}: {
  device: Device
  active: DeviceSection
  chatActionsRef?: Ref<HTMLDivElement>
}) {
  const { navigate } = useRouter()
  const cap = getDeviceSectionCapabilities(device)

  const items: { id: DeviceSection; label: string; icon: React.ReactNode; disabled?: boolean }[] = [
    { id: 'chat', label: '对话', icon: <MessageSquare size={14} /> },
    ...(cap.probe ? [{ id: 'probe' as const, label: '探针', icon: <Activity size={14} /> }] : []),
    ...(cap.music ? [{ id: 'music' as const, label: '音乐', icon: <Music2 size={14} /> }] : []),
    ...(cap.terminal ? [{ id: 'terminal' as const, label: '终端', icon: <Terminal size={14} />, disabled: !cap.online && active !== 'terminal' }] : []),
    ...(cap.files ? [{ id: 'files' as const, label: '文件', icon: <FolderOpen size={14} />, disabled: !cap.online && active !== 'files' }] : []),
    { id: 'detail', label: '详情', icon: <Info size={14} /> },
    ...(cap.sms ? [{ id: 'sms' as const, label: '短信', icon: <Mail size={14} />, disabled: !cap.online && active !== 'sms' }] : []),
  ]

  function go(sec: DeviceSection) {
    if (sec === active) return
    navigate(deviceSectionPath(device, sec))
  }

  return (
    <div
      className="flex items-center justify-between gap-3 px-4 py-2.5 border-b flex-none overflow-x-auto"
      style={{ background: 'var(--mf-card)', borderColor: 'var(--mf-border)' }}
    >
      <div className="flex items-center gap-2.5 min-w-0 flex-none">
        <DeviceIdentity device={device} compact />
        <div className="min-w-0">
          <div className="text-[13.5px] font-semibold truncate max-w-[180px]" style={{ color: 'var(--mf-ink)' }}>
            {device.name}
          </div>
        </div>
        <Connection state={device.conn_state} />
        {active === 'chat' && chatActionsRef && (
          <div ref={chatActionsRef} className="flex items-center gap-1.5 flex-none" />
        )}
      </div>

      <div className="mf-seg flex-none" role="tablist" aria-label="设备功能切换">
        {items.map(item => (
          <button
            key={item.id}
            type="button"
            role="tab"
            aria-selected={active === item.id}
            disabled={item.disabled}
            className={`mf-seg-btn ${active === item.id ? 'is-active' : ''}`}
            style={item.disabled ? { opacity: 0.45, cursor: 'not-allowed' } : undefined}
            onClick={() => !item.disabled && go(item.id)}
          >
            {item.icon}
            <span>{item.label}</span>
          </button>
        ))}
      </div>
    </div>
  )
}
