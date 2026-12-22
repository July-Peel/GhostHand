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
      <div className="music-source-health">
        <span>音源状态（开发夹具）：已加载 2 个源 · 默认无损源、备用源 B</span>
        <button type="button" className="text-button" onClick={onOpenAudioSettings}>音源管理</button>
      </div>
    )
  }

  const node = query.data?.find(n => n.device_id === deviceId)
  const loaded = node?.loaded_sources?.length ?? 0

  return (
    <div className="music-source-health">
      <span>
        {query.isPending
          ? '正在读取设备音源状态…'
          : node
            ? `已加载音源 ${loaded} 个 · 同步状态：${node.sync_state}${node.detail ? ' · ' + node.detail : ''}`
            : '当前节点尚未同步自定义音源，可在「系统设置 → 音频」推送。'}
      </span>
      <button type="button" className="text-button" onClick={onOpenAudioSettings}>管理音源</button>
    </div>
  )
}
