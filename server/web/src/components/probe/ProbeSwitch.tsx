import { Badge, Group, Switch, Text } from '@mantine/core'

const SYNC_STAGE_LABELS: Record<string, { text: string; color: string }> = {
  saved: { text: '已保存', color: 'gray' },
  awaiting_apply: { text: '下发中', color: 'yellow' },
  awaiting_first_sample: { text: '等待采样', color: 'yellow' },
  measuring: { text: '测量中', color: 'teal' },
  stale: { text: '过期', color: 'yellow' },
  disabled: { text: '已关闭', color: 'gray' },
  error: { text: '失败', color: 'red' },
}

export function ProbeSwitch({
  enabled,
  hostEnabled,
  hostSupported,
  syncStage,
  revision,
  appliedRevision,
  pending,
  disabled,
  onToggleEnabled,
  onToggleHost,
}: {
  enabled: boolean
  hostEnabled: boolean
  hostSupported: boolean
  syncStage: string
  revision: number
  appliedRevision: number | null
  pending: boolean
  disabled?: boolean
  onToggleEnabled: (next: boolean) => void
  onToggleHost: (next: boolean) => void
}) {
  const stage = SYNC_STAGE_LABELS[syncStage] ?? { text: syncStage, color: 'gray' }

  return (
    <Group justify="space-between" wrap="wrap" gap="sm">
      <Group gap="sm" wrap="wrap">
        <Switch
          label="设备探针"
          checked={enabled}
          disabled={pending || disabled}
          onChange={e => onToggleEnabled(e.currentTarget.checked)}
        />
        <Badge size="xs" variant="dot" color={stage.color}>{stage.text}</Badge>
        <Text size="xs" c="dimmed" className="tabular-nums">
          v{revision}{appliedRevision !== null ? ` / 已应用 v${appliedRevision}` : ''}
        </Text>
      </Group>

      {hostSupported && (
        <Switch
          size="xs"
          label="主机资源采样"
          checked={hostEnabled}
          disabled={pending || disabled}
          onChange={e => onToggleHost(e.currentTarget.checked)}
        />
      )}
    </Group>
  )
}
