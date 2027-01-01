import { useCallback, useEffect, useState } from 'react'
import { FolderOpen, RefreshCw, Terminal } from 'lucide-react'
import type { Device } from '../api'
import { TerminalSurface, terminalShellNames } from '../terminal-modal'
import type { TerminalShell, TerminalStatus } from '../terminal-modal'
import { useRouter } from '../app/router'
import { MfBadge, MfButton, MfSegmented } from '../ui/Primitives'

export function TerminalPage({
  device,
  splitActive = false,
  canSplit = false,
  onToggleSplit,
}: {
  device: Device
  splitActive?: boolean
  canSplit?: boolean
  onToggleSplit?: () => void
}) {
  const { search, registerGuard, setSearchParams } = useRouter()
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  const allowedShells: TerminalShell[] = device.platform === 'windows' ? ['powershell', 'cmd'] : ['sh']
  const paramShell = new URLSearchParams(search).get('shell') as TerminalShell | null
  const initialShell: TerminalShell = paramShell && allowedShells.includes(paramShell) ? paramShell : allowedShells[0]

  const [shell, setShell] = useState<TerminalShell>(initialShell)
  const [status, setStatus] = useState<TerminalStatus>({ state: 'connecting', text: '连接中…' })
  const [sessionKey, setSessionKey] = useState(1)

  const handleStatus = useCallback((next: TerminalStatus) => setStatus(next), [])

  useEffect(() => {
    if (!online || status.state !== 'connected') return
    return registerGuard(next => {
      if ((next.kind === 'device_terminal' || next.kind === 'device_files') && next.deviceId === device.id) {
        return true
      }
      return window.confirm(`离开页面将断开「${device.name}」的终端会话，确定离开？`)
    })
  }, [online, status.state, device.id, device.name, registerGuard])

  const badgeTone = !online ? 'muted' : status.state === 'connected' ? 'ok' : status.state === 'connecting' ? 'warn' : 'muted'
  const badgeText = !online ? '离线' : status.state === 'connected' ? '已连接' : status.state === 'connecting' ? '连接中' : '已断开'

  return (
    <div className="h-full flex flex-col min-h-0">
      <div
        className="flex flex-wrap items-center justify-between gap-2 px-4 py-2 shrink-0 border-b"
        style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
      >
        <div className="flex items-center gap-2 min-w-0">
          <Terminal size={16} className="shrink-0" style={{ color: 'var(--mf-ink)' }} />
          <span className="text-[13.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
            {device.name}
          </span>
          <MfBadge size="sm" tone={badgeTone} dot>
            {badgeText}
          </MfBadge>
        </div>

        <div className="flex items-center gap-2 flex-wrap">
          {allowedShells.length > 1 && (
            <MfSegmented
              value={shell}
              onChange={next => {
                setShell(next)
                setSearchParams(p => { p.set('shell', next) }, true)
                setSessionKey(k => k + 1)
              }}
              options={allowedShells.map(item => ({ value: item, label: terminalShellNames[item] }))}
            />
          )}
          {canSplit && onToggleSplit && (
            <MfButton
              size="xs"
              variant={splitActive ? 'primary' : 'default'}
              leftIcon={<FolderOpen size={13} />}
              disabled={!online && !splitActive}
              onClick={onToggleSplit}
            >
              {splitActive ? '退出分屏' : '分屏文件'}
            </MfButton>
          )}
          <MfButton
            size="xs"
            variant="default"
            leftIcon={<RefreshCw size={13} />}
            disabled={!online}
            onClick={() => setSessionKey(k => k + 1)}
          >
            重连
          </MfButton>
        </div>
      </div>

      {!online ? (
        <div className="flex-1 flex items-center justify-center">
          <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>设备离线，无法连接终端</span>
        </div>
      ) : (
        <div className="flex-1 min-h-0 p-2 sm:p-3">
          <TerminalSurface
            key={`${device.id}:${shell}:${sessionKey}`}
            deviceID={device.id}
            deviceName={device.name}
            shell={shell}
            onStatusChange={handleStatus}
          />
        </div>
      )}
    </div>
  )
}
