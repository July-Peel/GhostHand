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
import { DeviceIdentity } from './DeviceIdentity'
import { Connection } from '../../device-ui'

export type DeviceSection = 'chat' | 'probe' | 'music' | 'terminal' | 'files' | 'detail' | 'sms'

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
  const probeOk = isDeviceProbeEligibleClient(device).eligible
  const musicOk = !device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'android')
  const terminalOk = !device.is_demo
  const filesOk = !device.is_demo && !device.revoked && device.platform !== 'chat'
  const smsOk = !device.is_demo && !device.revoked && device.platform === 'android'
  const terminalOnline = device.conn_state === 'online' || device.conn_state === 'unstable'

  const items: { id: DeviceSection; label: string; icon: React.ReactNode; disabled?: boolean }[] = [
    { id: 'chat', label: '对话', icon: <MessageSquare size={14} /> },
    ...(probeOk ? [{ id: 'probe' as const, label: '探针', icon: <Activity size={14} /> }] : []),
    ...(musicOk ? [{ id: 'music' as const, label: '音乐', icon: <Music2 size={14} /> }] : []),
    ...(terminalOk ? [{ id: 'terminal' as const, label: '终端', icon: <Terminal size={14} />, disabled: !terminalOnline && active !== 'terminal' }] : []),
    ...(filesOk ? [{ id: 'files' as const, label: '文件', icon: <FolderOpen size={14} />, disabled: !terminalOnline && active !== 'files' }] : []),
    { id: 'detail', label: '详情', icon: <Info size={14} /> },
    ...(smsOk ? [{ id: 'sms' as const, label: '短信', icon: <Mail size={14} />, disabled: !terminalOnline && active !== 'sms' }] : []),
  ]

  function go(sec: DeviceSection) {
    if (sec === active) return
    switch (sec) {
      case 'chat': navigate(deviceChatPath(device.id)); break
      case 'probe': navigate(deviceProbePath(device.id)); break
      case 'music': navigate(deviceMusicPath(device.id)); break
      case 'terminal': navigate(deviceTerminalPath(device.id, device.platform === 'windows' ? 'powershell' : 'sh')); break
      case 'files': navigate(deviceFilesPath(device.id)); break
      case 'detail': navigate(deviceDetailPath(device.id)); break
      case 'sms': navigate(deviceSmsPath(device.id)); break
    }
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
