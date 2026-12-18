import { LoaderCircle } from 'lucide-react'

const SYNC_STAGE_LABELS: Record<string, { text: string; tone: string }> = {
  saved: { text: '已保存', tone: 'neutral' },
  awaiting_apply: { text: '等待设备应用', tone: 'warn' },
  awaiting_first_sample: { text: '等待首个结果', tone: 'warn' },
  measuring: { text: '测量中', tone: 'ok' },
  stale: { text: '数据过期', tone: 'warn' },
  disabled: { text: '已关闭', tone: 'neutral' },
  error: { text: '应用失败', tone: 'danger' },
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
  const stage = SYNC_STAGE_LABELS[syncStage] ?? { text: syncStage, tone: 'neutral' }

  return (
    <div className="probe-switch-bar">
      <div className="probe-switch-group">
        <button
          type="button"
          role="switch"
          aria-checked={enabled}
          className={'probe-toggle-btn' + (enabled ? ' is-on' : '')}
          disabled={pending || disabled}
          onClick={() => onToggleEnabled(!enabled)}
        >
          {pending && <LoaderCircle size={14} className="spin" aria-hidden="true" />}
          <span>{enabled ? '设备探针已开启' : '设备探针已关闭'}</span>
        </button>
        <span className={`probe-stage-pill tone-${stage.tone}`} role="status">
          {stage.text}
        </span>
        <span className="probe-rev-meta">
          配置 v{revision}{appliedRevision !== null ? ` · 已应用 v${appliedRevision}` : ''}
        </span>
      </div>

      {hostSupported && (
        <label className="probe-host-toggle">
          <input
            type="checkbox"
            checked={hostEnabled}
            disabled={pending || disabled}
            onChange={e => onToggleHost(e.currentTarget.checked)}
          />
          <span>主机资源采样（可选）</span>
        </label>
      )}
    </div>
  )
}
