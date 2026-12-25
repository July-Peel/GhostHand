import { Pencil, Pause, Play, Trash2 } from 'lucide-react'
import type { ProbeTarget } from '../../services/probes'
import { formatEndpoint, formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'

const timeFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })

export function TargetTable({
  targets,
  selectedTargetId,
  busy,
  onSelect,
  onEdit,
  onToggleEnabled,
  onRetire,
}: {
  targets: ProbeTarget[]
  selectedTargetId: string | null
  busy: boolean
  onSelect: (targetId: string) => void
  onEdit: (target: ProbeTarget) => void
  onToggleEnabled: (target: ProbeTarget) => void
  onRetire: (target: ProbeTarget) => void
}) {
  if (targets.length === 0) {
    return <p className="probe-empty-note">尚未配置监测目标。可在上方勾选全局 TCPing 地址，或点击右上角「自定义目标」单独添加。</p>
  }

  return (
    <div className="target-table-wrap">
      <table className="target-table">
        <thead>
          <tr>
            <th>目标别名</th>
            <th>地址与端口</th>
            <th>地址族</th>
            <th>最新状态</th>
            <th>当前延迟</th>
            <th>近 5 分钟超时率</th>
            <th>样本数 (N)</th>
            <th>操作</th>
          </tr>
        </thead>
        <tbody>
          {targets.map(target => {
            const selected = target.target_id === selectedTargetId
            const retired = target.retired_at !== null
            const s = target.stats_5m
            const isFail = s.latest_outcome !== null && s.latest_outcome !== 'ok'
            return (
              <tr
                key={target.target_id}
                className={(selected ? 'is-selected ' : '') + (retired ? 'is-retired' : '')}
                onClick={() => onSelect(target.target_id)}
              >
                <td>
                  <button
                    type="button"
                    className="target-select-link"
                    aria-current={selected ? 'true' : undefined}
                    onClick={e => { e.stopPropagation(); onSelect(target.target_id) }}
                  >
                    {target.color && (
                      <span
                        className="preset-color-dot"
                        style={{ backgroundColor: target.color, display: 'inline-block', marginRight: 6 }}
                      />
                    )}
                    <strong>{target.label}</strong>
                  </button>
                  {target.preset_id && !retired && <span className="target-tag">全局</span>}
                  {!target.preset_id && !retired && <span className="target-tag">自定义</span>}
                  {retired && <span className="target-tag">已退役（仅查历史）</span>}
                  {!retired && !target.enabled && <span className="target-tag">已停用</span>}
                  {target.apply_error_code && <span className="target-tag is-error">{target.apply_error_code}</span>}
                </td>
                <td><code>{formatEndpoint(target.host, target.port)}</code></td>
                <td>{target.family.toUpperCase()}</td>
                <td>
                  {s.latest_outcome ? (
                    <span className={'outcome-pill ' + (isFail ? 'is-bad' : 'is-ok')}>
                      {TCP_OUTCOME_LABELS[s.latest_outcome]}
                    </span>
                  ) : '等待样本'}
                  {s.last_ok_at && (
                    <small className="target-subtime">成功 {timeFmt.format(s.last_ok_at)}</small>
                  )}
                </td>
                <td className="num-cell">
                  {isFail ? '—' : formatLatencyMs(s.current_latency_us)}
                </td>
                <td className="num-cell">
                  {formatRatePct(s.timeout_rate_pct, s.timeout_n, s.connection_n)}
                </td>
                <td className="num-cell">
                  {s.connection_n}{s.dns_error_n > 0 ? ` (+${s.dns_error_n} DNS)` : ''}
                </td>
                <td onClick={e => e.stopPropagation()}>
                  {!retired && (
                    <div className="target-row-actions">
                      <button
                        type="button"
                        className="icon-button"
                        title={target.enabled ? '停用目标' : '恢复启用'}
                        aria-label={target.enabled ? `停用 ${target.label}` : `启用 ${target.label}`}
                        disabled={busy}
                        onClick={() => onToggleEnabled(target)}
                      >
                        {target.enabled ? <Pause size={14} /> : <Play size={14} />}
                      </button>
                      <button
                        type="button"
                        className="icon-button"
                        title="编辑目标"
                        aria-label={`编辑 ${target.label}`}
                        disabled={busy}
                        onClick={() => onEdit(target)}
                      >
                        <Pencil size={14} />
                      </button>
                      <button
                        type="button"
                        className="icon-button"
                        title="退役目标"
                        aria-label={`退役 ${target.label}`}
                        disabled={busy}
                        onClick={() => onRetire(target)}
                      >
                        <Trash2 size={14} />
                      </button>
                    </div>
                  )}
                </td>
              </tr>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}
