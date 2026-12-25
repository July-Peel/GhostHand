import { Button, Group, Text } from '@mantine/core'
import { useQuery } from '@tanstack/react-query'
import { request } from '../../api'
import { isDevMockEnabled } from '../../mocks/probes'

type MusicDeviceNode = {
  device_id: string
  sync_state: string
  detail: string
  loaded_sources: { id: string; name: string; state: string; error?: string }[] | null
}

export function SourceHealth({ deviceId, onOpenAudioSettings }: { deviceId: string; onOpenAudioSettings: () => void }) {
  const query = useQuery({
    queryKey: ['audio-devices'],
    queryFn: () => request<MusicDeviceNode[]>('/api/music/devices'),
    enabled: !isDevMockEnabled(),
  })

  if (isDevMockEnabled()) {
    return (
      <Group justify="space-between" gap="xs">
        <Text size="xs" c="dimmed">音源：2 个已加载（Mock）</Text>
        <Button variant="subtle" size="compact-xs" onClick={onOpenAudioSettings}>管理音源</Button>
      </Group>
    )
  }

  const node = query.data?.find(n => n.device_id === deviceId)
  const loaded = node?.loaded_sources?.length ?? 0

  return (
    <Group justify="space-between" gap="xs" wrap="wrap">
      <Text size="xs" c="dimmed">
        {query.isPending
          ? '读取音源状态…'
          : node
            ? `已加载 ${loaded} 个音源 · ${node.sync_state}${node.detail ? ' · ' + node.detail : ''}`
            : '尚未同步音源'}
      </Text>
      <Button variant="subtle" size="compact-xs" onClick={onOpenAudioSettings}>管理音源</Button>
    </Group>
  )
}
