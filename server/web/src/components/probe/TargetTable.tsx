import { useMemo } from 'react'
import { createPortal } from 'react-dom'
import { GripVertical, Pause, Pencil, Play, Trash2 } from 'lucide-react'
import type { ProbeTarget } from '../../services/probes'
import { formatEndpoint, formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'
import { useSortableList } from '../common/useSortableList'
import { MfBadge } from '../../ui/Primitives'

const timeFmt = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })

export function TargetTable({
  targets,
  selectedTargetId,
  busy,
  onSelect,
  onEdit,
  onToggleEnabled,
  onDelete,
  onReorder,
}: {
  targets: ProbeTarget[]
  selectedTargetId: string | null
  busy: boolean
  onSelect: (targetId: string) => void
  onEdit: (target: ProbeTarget) => void
  onToggleEnabled: (target: ProbeTarget) => void
  onDelete: (target: ProbeTarget) => void
  onReorder?: (targetIds: string[]) => void
}) {
  const activeTargets = useMemo(
    () => targets.filter(t => t.retired_at === null),
    [targets],
  )
  const canReorder = Boolean(onReorder) && !busy && activeTargets.length > 1

  const {
    orderedItems,
    activeDrag,
    containerProps,
    registerOverlay,
    registerItem,
    wasJustDragging,
  } = useSortableList({
    items: activeTargets,
    getId: t => t.target_id,
    disabled: !canReorder,
    layout: 'vertical',
    onCommit: (_nextItems, nextIds) => {
      onReorder?.(nextIds)
    },
  })

  const top3EnabledIds = useMemo(
    () => new Set(orderedItems.filter(t => t.enabled).slice(0, 3).map(t => t.target_id)),
    [orderedItems],
  )

  if (activeTargets.length === 0) {
    return (
      <div className="py-6 text-center text-[13px]" style={{ color: 'var(--mf-muted)' }}>
        暂无监测目标
      </div>
    )
  }

  return (
    <>
      <div className="overflow-x-auto">
        <table className="mf-table min-w-[640px]">
          <thead>
            <tr>
              {onReorder && <th className="w-8 px-1" aria-label="排序" />}
              <th>目标</th>
              <th>端点</th>
              <th>状态</th>
              <th className="!text-right">延迟</th>
              <th className="!text-right">5分超时</th>
              <th className="!text-right">样本</th>
              <th className="!text-right">操作</th>
            </tr>
          </thead>
          <tbody {...containerProps}>
            {orderedItems.map(target => {
              const selected = target.target_id === selectedTargetId
              const isPlaceholder = activeDrag?.id === target.target_id
              const s = target.stats_5m
              const isFail = s.latest_outcome !== null && s.latest_outcome !== 'ok'

              return (
                <tr
                  key={target.target_id}
                  ref={registerItem(target.target_id)}
                  data-sortable-id={canReorder ? target.target_id : undefined}
                  onClick={() => {
                    if (wasJustDragging()) return
                    onSelect(target.target_id)
                  }}
                  style={{
                    background: isPlaceholder || selected ? 'var(--mf-info-bg)' : undefined,
                    opacity: isPlaceholder ? 0.38 : 1,
                    cursor: canReorder ? 'grab' : 'pointer',
                    willChange: canReorder ? 'transform' : undefined,
                    outline: isPlaceholder ? '1.5px dashed var(--mf-accent)' : undefined,
                    outlineOffset: isPlaceholder ? -1.5 : undefined,
                  }}
                >
                  {onReorder && (
                    <td className="!px-1" onClick={e => e.stopPropagation()}>
                      <button
                        type="button"
                        className="mf-icon-btn sm ghost"
                        data-drag-handle="true"
                        disabled={!canReorder}
                        title={canReorder && !activeDrag ? '拖拽排序' : undefined}
                        aria-label={`拖拽排序 ${target.label}`}
                        style={{ cursor: canReorder ? 'grab' : 'default', touchAction: 'none' }}
                      >
                        <GripVertical size={13} />
                      </button>
                    </td>
                  )}
                  <td>
                    <div className="flex items-center gap-1.5 flex-nowrap">
                      {target.color && (
                        <span
                          className="inline-block w-2 h-2 rounded-full flex-none"
                          style={{ background: target.color }}
                        />
                      )}
                      <span className="text-[13px] font-semibold truncate">{target.label}</span>
                      {top3EnabledIds.has(target.target_id) && (
                        <MfBadge size="sm" tone="info">主页</MfBadge>
                      )}
                      {target.preset_id && <MfBadge size="sm" tone="muted">全局</MfBadge>}
                      {!target.enabled && <MfBadge size="sm" tone="muted">停用</MfBadge>}
                      {target.apply_error_code && (
                        <MfBadge size="sm" tone="danger">{target.apply_error_code}</MfBadge>
                      )}
                    </div>
                  </td>
                  <td>
                    <code
                      className="text-[12px] px-1.5 py-0.5 rounded-[6px]"
                      style={{ fontFamily: 'var(--mf-mono)', background: 'var(--mf-card-subtle)', color: 'var(--mf-ink)' }}
                    >
                      {formatEndpoint(target.host, target.port)}
                    </code>
                  </td>
                  <td>
                    <div className="flex items-center gap-1.5 flex-nowrap">
                      {s.latest_outcome ? (
                        <MfBadge size="sm" tone={isFail ? 'danger' : 'ok'}>
                          {TCP_OUTCOME_LABELS[s.latest_outcome]}
                        </MfBadge>
                      ) : (
                        <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>等待</span>
                      )}
                      {s.last_ok_at && (
                        <span className="text-[11px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                          {timeFmt.format(s.last_ok_at)}
                        </span>
                      )}
                    </div>
                  </td>
                  <td className="text-right tabular-nums">
                    {isFail ? '—' : formatLatencyMs(s.current_latency_us)}
                  </td>
                  <td className="text-right tabular-nums">
                    {formatRatePct(s.timeout_rate_pct, s.timeout_n, s.connection_n)}
                  </td>
                  <td className="text-right tabular-nums">
                    {s.connection_n}{s.dns_error_n > 0 ? ` (+${s.dns_error_n})` : ''}
                  </td>
                  <td className="text-right" onClick={e => e.stopPropagation()}>
                    <div className="inline-flex items-center justify-end gap-1 flex-nowrap">
                      <button
                        type="button"
                        className="mf-icon-btn sm ghost"
                        title={target.enabled ? '停用' : '启用'}
                        aria-label={target.enabled ? '停用' : '启用'}
                        disabled={busy}
                        onClick={() => onToggleEnabled(target)}
                      >
                        {target.enabled ? <Pause size={13} /> : <Play size={13} />}
                      </button>
                      <button
                        type="button"
                        className="mf-icon-btn sm ghost"
                        title="编辑"
                        aria-label="编辑"
                        disabled={busy}
                        onClick={() => onEdit(target)}
                      >
                        <Pencil size={13} />
                      </button>
                      <button
                        type="button"
                        className="mf-icon-btn sm ghost"
                        title="删除"
                        aria-label="删除"
                        disabled={busy}
                        style={{ color: 'var(--mf-danger-fg)' }}
                        onClick={() => onDelete(target)}
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>

      {activeDrag && createPortal(
        <div
          ref={registerOverlay}
          className="fixed top-0 left-0 z-[1200] pointer-events-none"
          style={{ width: activeDrag.width, willChange: 'transform' }}
        >
          <div
            className="rounded-[12px] px-3 py-2 flex items-center justify-between gap-3"
            style={{
              background: 'var(--mf-card)',
              border: '2px solid var(--mf-accent)',
              boxShadow: 'var(--mf-shadow-lg)',
            }}
          >
            <div className="flex items-center gap-2 min-w-0">
              <GripVertical size={14} style={{ color: 'var(--mf-accent)', flexShrink: 0 }} />
              {activeDrag.item.color && (
                <span
                  className="inline-block w-2 h-2 rounded-full flex-none"
                  style={{ background: activeDrag.item.color }}
                />
              )}
              <span className="text-[12.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
                {activeDrag.item.label}
              </span>
              {activeDrag.item.preset_id && <MfBadge size="sm" tone="muted">全局</MfBadge>}
              <code
                className="text-[11.5px] px-1.5 py-0.5 rounded-[5px]"
                style={{ fontFamily: 'var(--mf-mono)', background: 'var(--mf-card-subtle)', color: 'var(--mf-ink)' }}
              >
                {formatEndpoint(activeDrag.item.host, activeDrag.item.port)}
              </code>
            </div>
            <span className="text-[12px] font-semibold tabular-nums flex-none" style={{ color: 'var(--mf-muted)' }}>
              {activeDrag.item.stats_5m.latest_outcome && activeDrag.item.stats_5m.latest_outcome !== 'ok'
                ? TCP_OUTCOME_LABELS[activeDrag.item.stats_5m.latest_outcome]
                : formatLatencyMs(activeDrag.item.stats_5m.current_latency_us)}
            </span>
          </div>
        </div>,
        document.body,
      )}
    </>
  )
}
