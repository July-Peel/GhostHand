import { useCallback, useEffect, useState } from 'react'
import { Badge, Box, Button, Center, Group, SegmentedControl, Text } from '@mantine/core'
import { FolderOpen, RefreshCw, Terminal } from 'lucide-react'
import type { Device } from '../api'
import { TerminalSurface, terminalShellNames } from '../terminal-modal'
import type { TerminalShell, TerminalStatus } from '../terminal-modal'
import { useRouter } from '../app/router'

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

  const badgeColor = !online ? 'gray' : status.state === 'connected' ? 'teal' : status.state === 'connecting' ? 'yellow' : 'gray'
  const badgeText = !online ? '离线' : status.state === 'connected' ? '已连接' : status.state === 'connecting' ? '连接中' : '已断开'

  return (
    <Box h="100%" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
      <Group
        px="md"
        py="xs"
        justify="space-between"
        wrap="wrap"
        gap="xs"
        style={{ borderBottom: '1px solid var(--mantine-color-default-border)', flexShrink: 0 }}
      >
        <Group gap="xs">
          <Terminal size={16} />
          <Text fw={600} size="sm">{device.name}</Text>
          <Badge size="xs" variant="dot" color={badgeColor}>{badgeText}</Badge>
        </Group>

        <Group gap="xs">
          {allowedShells.length > 1 && (
            <SegmentedControl
              size="xs"
              value={shell}
              onChange={val => {
                const next = val as TerminalShell
                setShell(next)
                setSearchParams(p => { p.set('shell', next) }, true)
                setSessionKey(k => k + 1)
              }}
              data={allowedShells.map(item => ({ value: item, label: terminalShellNames[item] }))}
            />
          )}
          {canSplit && onToggleSplit && (
            <Button
              size="xs"
              variant={splitActive ? 'light' : 'default'}
              leftSection={<FolderOpen size={13} />}
              disabled={!online && !splitActive}
              onClick={onToggleSplit}
            >
              {splitActive ? '退出分屏' : '分屏文件'}
            </Button>
          )}
          <Button
            size="xs"
            variant="default"
            leftSection={<RefreshCw size={13} />}
            disabled={!online}
            onClick={() => setSessionKey(k => k + 1)}
          >
            重连
          </Button>
        </Group>
      </Group>

      {!online ? (
        <Center flex={1}>
          <Text size="sm" c="dimmed">设备离线，无法连接终端</Text>
        </Center>
      ) : (
        <Box flex={1} p={{ base: 'xs', sm: 'sm' }} style={{ minHeight: 0 }}>
          <TerminalSurface
            key={`${device.id}:${shell}:${sessionKey}`}
            deviceID={device.id}
            deviceName={device.name}
            shell={shell}
            onStatusChange={handleStatus}
          />
        </Box>
      )}
    </Box>
  )
}
