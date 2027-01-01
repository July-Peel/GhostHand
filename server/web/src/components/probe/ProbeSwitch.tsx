import { MfBadge, MfSwitch } from '../../ui/Primitives'

const SYNC_STAGE_LABELS: Record<string, { text: string; tone: 'ok' | 'warn' | 'danger' | 'muted' }> = {
  saved: { text: '已保存', tone: 'muted' },
  awaiting_apply: { text: '下发中', tone: 'warn' },
  awaiting_first_sample: { text: '等待采样', tone: 'warn' },
  measuring: { text: '测量中', tone: 'ok' },
  stale: { text: '过期', tone: 'warn' },
  disabled: { text: '已关闭', tone: 'muted' },
  error: { text: '失败', tone: 'danger' },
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
  const stage = SYNC_STAGE_LABELS[syncStage] ?? { text: syncStage, tone: 'muted' as const }

  return (
    <div className="flex items-center justify-between flex-wrap gap-3">
      <div className="flex items-center flex-wrap gap-3">
        <div className="flex items-center gap-2">
          <MfSwitch
            checked={enabled}
            disabled={pending || disabled}
            ariaLabel="设备探针"
            onChange={onToggleEnabled}
          />
          <span className="text-[13.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
            设备探针
          </span>
        </div>
        <MfBadge tone={stage.tone} size="sm" dot>{stage.text}</MfBadge>
        <span className="text-[12px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>
          v{revision}{appliedRevision !== null ? ` / 已应用 v${appliedRevision}` : ''}
        </span>
      </div>

      {hostSupported && (
        <div className="flex items-center gap-2">
          <span className="text-[12.5px] font-medium" style={{ color: 'var(--mf-muted)' }}>
            主机资源采样
          </span>
          <MfSwitch
            checked={hostEnabled}
            disabled={pending || disabled}
            ariaLabel="主机资源采样"
            onChange={onToggleHost}
          />
        </div>
      )}
    </div>
  )
}
