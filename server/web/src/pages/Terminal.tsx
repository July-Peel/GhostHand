import { useCallback, useEffect, useState } from 'react'
import { Terminal } from 'lucide-react'
import type { Device } from '../api'
import { TerminalSurface, terminalShellNames } from '../terminal-modal'
import type { TerminalShell, TerminalStatus } from '../terminal-modal'
import { deviceDetailPath, useRouter } from '../app/router'

/** Standalone Terminal panel (`/devices/:id/terminal`, zero `showModal`, explicit disconnect warning on leave). */
export function TerminalPage({ device }: { device: Device }) {
  const { search, navigate, registerGuard, setSearchParams } = useRouter()
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  const allowedShells: TerminalShell[] = device.platform === 'windows' ? ['powershell', 'cmd'] : ['sh']
  const paramShell = new URLSearchParams(search).get('shell') as TerminalShell | null
  const initialShell: TerminalShell = paramShell && allowedShells.includes(paramShell) ? paramShell : allowedShells[0]

  const [shell, setShell] = useState<TerminalShell>(initialShell)
  const [status, setStatus] = useState<TerminalStatus>({ state: 'connecting', text: '准备连接…' })
  const [sessionKey, setSessionKey] = useState(1)

  const handleStatus = useCallback((next: TerminalStatus) => setStatus(next), [])

  // Explicit navigation guard while terminal connection is active (Stage 2 §1).
  useEffect(() => {
    if (!online || status.state !== 'connected') return
    return registerGuard(() =>
      window.confirm(`设备「${device.name}」的远程终端已连接，离开页面将关闭本次终端会话。确定离开吗？`),
    )
  }, [online, status.state, device.name, registerGuard])

  return (
    <div className="terminal-page">
      <header className="terminal-page-bar">
        <div className="terminal-page-title">
          <Terminal size={17} aria-hidden="true" />
          <h1>远程终端 · {device.name}</h1>
          <span className={`probe-stage-pill tone-${!online ? 'neutral' : status.state === 'connected' ? 'ok' : status.state === 'connecting' ? 'warn' : 'neutral'}`}>
            {!online ? '设备离线' : status.state === 'connected' ? '已连接' : status.state === 'connecting' ? '连接中' : '已断开'}
          </span>
        </div>

        <div className="agent-actions">
          {allowedShells.length > 1 && allowedShells.map(item => (
            <button
              key={item}
              type="button"
              className={shell === item ? 'primary-button' : 'secondary-button'}
              onClick={() => {
                setShell(item)
                setSearchParams(p => { p.set('shell', item) }, true)
                setSessionKey(k => k + 1)
              }}
            >
              {terminalShellNames[item]}
            </button>
          ))}
          <button
            type="button"
            className="secondary-button"
            disabled={!online}
            onClick={() => setSessionKey(k => k + 1)}
          >
            重连
          </button>
          <button
            type="button"
            className="secondary-button"
            onClick={() => navigate(deviceDetailPath(device.id))}
          >
            返回详情
          </button>
        </div>
      </header>

      {!online ? (
        <div className="centered-state">
          <p>设备当前离线，无法建立远程终端会话。</p>
        </div>
      ) : (
        <div className="terminal-page-body">
          <TerminalSurface
            key={`${device.id}-${shell}-${sessionKey}`}
            deviceID={device.id}
            deviceName={device.name}
            shell={shell}
            onStatusChange={handleStatus}
            onClose={() => navigate(deviceDetailPath(device.id))}
          />
        </div>
      )}
    </div>
  )
}
