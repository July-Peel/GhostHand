import { useQuery } from '@tanstack/react-query'
import { request } from '../../api'
import { isDevMockEnabled } from '../../mocks/probes'
import { MfButton } from '../../ui/Primitives'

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
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs" style={{ color: 'var(--mf-muted)' }}>音源：2 个已加载（Mock）</span>
        <MfButton variant="ghost" size="xs" onClick={onOpenAudioSettings}>管理音源</MfButton>
      </div>
    )
  }

  const node = query.data?.find(n => n.device_id === deviceId)
  const loaded = node?.loaded_sources?.length ?? 0

  return (
    <div className="flex items-center justify-between flex-wrap gap-2">
      <span className="text-xs" style={{ color: 'var(--mf-muted)' }}>
        {query.isPending
          ? '读取音源状态…'
          : node
            ? `已加载 ${loaded} 个音源 · ${node.sync_state}${node.detail ? ' · ' + node.detail : ''}`
            : '尚未同步音源'}
      </span>
      <MfButton variant="ghost" size="xs" onClick={onOpenAudioSettings}>管理音源</MfButton>
    </div>
  )
}
