import { Group, Tabs } from '@mantine/core'
import { Activity, FolderOpen, Info, MessageSquare, Music2, Terminal } from 'lucide-react'
import type { Device } from '../../api'
import { isDeviceProbeEligibleClient } from '../../services/probes'
import {
  deviceChatPath,
  deviceDetailPath,
  deviceFilesPath,
  deviceMusicPath,
  deviceProbePath,
  deviceTerminalPath,
  useRouter,
} from '../../app/router'

export type DeviceSection = 'chat' | 'probe' | 'music' | 'terminal' | 'files' | 'detail'

export function DeviceSubNav({ device, active }: { device: Device; active: DeviceSection }) {
  const { navigate } = useRouter()
  const probeOk = isDeviceProbeEligibleClient(device).eligible
  const musicOk = !device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'android')
  const terminalOk = !device.is_demo
  const terminalOnline = device.conn_state === 'online' || device.conn_state === 'unstable'

  function handleChange(value: string | null) {
    if (!value || value === active) return
    switch (value as DeviceSection) {
      case 'chat':
        navigate(deviceChatPath(device.id))
        break
      case 'probe':
        navigate(deviceProbePath(device.id))
        break
      case 'music':
        navigate(deviceMusicPath(device.id))
        break
      case 'terminal':
        navigate(deviceTerminalPath(device.id, device.platform === 'windows' ? 'powershell' : 'sh'))
        break
      case 'detail':
        navigate(deviceDetailPath(device.id))
        break
      case 'files':
        navigate(deviceFilesPath(device.id))
        break
    }
  }

  return (
    <Group
      px="sm"
      style={{
        borderBottom: '1px solid var(--mantine-color-default-border)',
        background: 'var(--mantine-color-body)',
        overflowX: 'auto',
        flexShrink: 0,
      }}
      wrap="nowrap"
    >
      <Tabs value={active} onChange={handleChange} variant="default">
        <Tabs.List style={{ flexWrap: 'nowrap', borderBottom: 0 }}>
          <Tabs.Tab value="chat" leftSection={<MessageSquare size={14} />}>对话</Tabs.Tab>
          {probeOk && <Tabs.Tab value="probe" leftSection={<Activity size={14} />}>探针</Tabs.Tab>}
          {musicOk && <Tabs.Tab value="music" leftSection={<Music2 size={14} />}>音乐</Tabs.Tab>}
          {terminalOk && (
            <Tabs.Tab value="terminal" leftSection={<Terminal size={14} />} disabled={!terminalOnline && active !== 'terminal'}>
              终端
            </Tabs.Tab>
          )}
          {!device.is_demo && !device.revoked && device.platform !== 'chat' && (
            <Tabs.Tab value="files" leftSection={<FolderOpen size={14} />} disabled={!terminalOnline && active !== 'files'}>
              文件
            </Tabs.Tab>
          )}
          <Tabs.Tab value="detail" leftSection={<Info size={14} />}>详情</Tabs.Tab>
        </Tabs.List>
      </Tabs>
    </Group>
  )
}
