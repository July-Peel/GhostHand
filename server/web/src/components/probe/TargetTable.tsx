import { useMemo } from 'react'
import { ActionIcon, Badge, Box, Code, Group, Paper, Portal, Table, Text, Tooltip, Transition } from '@mantine/core'
import { GripVertical, Pause, Pencil, Play, Trash2 } from 'lucide-react'
import type { ProbeTarget } from '../../services/probes'
import { formatEndpoint, formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'
import { useSortableList } from '../common/useSortableList'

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
    return <Text size="sm" c="dimmed" ta="center" py="md">暂无监测目标</Text>
  }

  return (
    <>
      <Table.ScrollContainer minWidth={640}>
        <Table highlightOnHover verticalSpacing="xs" horizontalSpacing="sm" fz="xs">
          <Table.Thead>
            <Table.Tr>
              {onReorder && <Table.Th w={32} px={4} aria-label="排序" />}
              <Table.Th>目标</Table.Th>
              <Table.Th>端点</Table.Th>
              <Table.Th>状态</Table.Th>
              <Table.Th ta="right">延迟</Table.Th>
              <Table.Th ta="right">5分超时</Table.Th>
              <Table.Th ta="right">样本</Table.Th>
              <Table.Th ta="right">操作</Table.Th>
            </Table.Tr>
          </Table.Thead>
          <Table.Tbody {...containerProps}>
            {orderedItems.map(target => {
              const selected = target.target_id === selectedTargetId
              const isPlaceholder = activeDrag?.id === target.target_id
              const s = target.stats_5m
              const isFail = s.latest_outcome !== null && s.latest_outcome !== 'ok'

              return (
                <Table.Tr
                  key={target.target_id}
                  ref={registerItem(target.target_id)}
                  data-sortable-id={canReorder ? target.target_id : undefined}
                  bg={isPlaceholder || selected ? 'var(--mantine-color-indigo-light)' : undefined}
                  opacity={isPlaceholder ? 0.38 : 1}
                  onClick={() => {
                    if (wasJustDragging()) return
                    onSelect(target.target_id)
                  }}
                  style={{
                    cursor: canReorder ? 'grab' : 'pointer',
                    willChange: canReorder ? 'transform' : undefined,
                    outline: isPlaceholder ? '1.5px dashed var(--mantine-color-indigo-5)' : undefined,
                    outlineOffset: isPlaceholder ? -1.5 : undefined,
                  }}
                >
                  {onReorder && (
                    <Table.Td px={4} onClick={e => e.stopPropagation()}>
                      <Tooltip label="拖拽排序" disabled={!canReorder || Boolean(activeDrag)}>
                        <ActionIcon
                          size="xs"
                          variant="subtle"
                          color="gray"
                          data-drag-handle="true"
                          disabled={!canReorder}
                          aria-label={`拖拽排序 ${target.label}`}
                          style={{ cursor: canReorder ? 'grab' : 'default', touchAction: 'none' }}
                        >
                          <GripVertical size={13} />
                        </ActionIcon>
                      </Tooltip>
                    </Table.Td>
                  )}
                  <Table.Td>
                    <Group gap={6} wrap="nowrap">
                      {target.color && (
                        <Box w={8} h={8} style={{ borderRadius: '50%', background: target.color, flexShrink: 0 }} />
                      )}
                      <Text size="xs" fw={600} truncate>{target.label}</Text>
                      {top3EnabledIds.has(target.target_id) && (
                        <Badge size="xs" variant="light" color="indigo">主页</Badge>
                      )}
                      {target.preset_id && <Badge size="xs" variant="default">全局</Badge>}
                      {!target.enabled && <Badge size="xs" color="gray">停用</Badge>}
                      {target.apply_error_code && <Badge size="xs" color="red">{target.apply_error_code}</Badge>}
                    </Group>
                  </Table.Td>
                  <Table.Td>
                    <Code fz="xs">{formatEndpoint(target.host, target.port)}</Code>
                  </Table.Td>
                  <Table.Td>
                    <Group gap={6} wrap="nowrap">
                      {s.latest_outcome ? (
                        <Badge size="xs" color={isFail ? 'red' : 'teal'}>{TCP_OUTCOME_LABELS[s.latest_outcome]}</Badge>
                      ) : (
                        <Text size="xs" c="dimmed">等待</Text>
                      )}
                      {s.last_ok_at && (
                        <Text size="10px" c="dimmed" className="tabular-nums">{timeFmt.format(s.last_ok_at)}</Text>
                      )}
                    </Group>
                  </Table.Td>
                  <Table.Td ta="right" className="tabular-nums">
                    {isFail ? '—' : formatLatencyMs(s.current_latency_us)}
                  </Table.Td>
                  <Table.Td ta="right" className="tabular-nums">
                    {formatRatePct(s.timeout_rate_pct, s.timeout_n, s.connection_n)}
                  </Table.Td>
                  <Table.Td ta="right" className="tabular-nums">
                    {s.connection_n}{s.dns_error_n > 0 ? ` (+${s.dns_error_n})` : ''}
                  </Table.Td>
                  <Table.Td ta="right" onClick={e => e.stopPropagation()}>
                    <Group gap={4} justify="flex-end" wrap="nowrap">
                      <Tooltip label={target.enabled ? '停用' : '启用'}>
                        <ActionIcon size="sm" variant="subtle" color="gray" disabled={busy} onClick={() => onToggleEnabled(target)}>
                          {target.enabled ? <Pause size={13} /> : <Play size={13} />}
                        </ActionIcon>
                      </Tooltip>
                      <Tooltip label="编辑">
                        <ActionIcon size="sm" variant="subtle" color="gray" disabled={busy} onClick={() => onEdit(target)}>
                          <Pencil size={13} />
                        </ActionIcon>
                      </Tooltip>
                      <Tooltip label="删除">
                        <ActionIcon size="sm" variant="subtle" color="red" disabled={busy} onClick={() => onDelete(target)}>
                          <Trash2 size={13} />
                        </ActionIcon>
                      </Tooltip>
                    </Group>
                  </Table.Td>
                </Table.Tr>
              )
            })}
          </Table.Tbody>
        </Table>
      </Table.ScrollContainer>

      <Portal>
        <Transition mounted={Boolean(activeDrag)} transition="pop" duration={150} exitDuration={0}>
          {transitionStyles =>
            activeDrag ? (
              <Box
                ref={registerOverlay}
                pos="fixed"
                top={0}
                left={0}
                w={activeDrag.width}
                style={{ zIndex: 1200, pointerEvents: 'none', willChange: 'transform' }}
              >
                <Paper
                  withBorder
                  shadow="xl"
                  radius="md"
                  px="sm"
                  py="xs"
                  bd="2px solid var(--mantine-color-indigo-5)"
                  style={transitionStyles}
                >
                  <Group justify="space-between" wrap="nowrap" gap="sm">
                    <Group gap={8} wrap="nowrap" miw={0}>
                      <GripVertical size={14} color="var(--mantine-color-indigo-5)" />
                      {activeDrag.item.color && (
                        <Box w={8} h={8} style={{ borderRadius: '50%', background: activeDrag.item.color, flexShrink: 0 }} />
                      )}
                      <Text size="xs" fw={600} truncate>{activeDrag.item.label}</Text>
                      {activeDrag.item.preset_id && <Badge size="xs" variant="default">全局</Badge>}
                      <Code fz="xs">{formatEndpoint(activeDrag.item.host, activeDrag.item.port)}</Code>
                    </Group>
                    <Text size="xs" fw={600} c="dimmed" className="tabular-nums" style={{ flexShrink: 0 }}>
                      {activeDrag.item.stats_5m.latest_outcome && activeDrag.item.stats_5m.latest_outcome !== 'ok'
                        ? TCP_OUTCOME_LABELS[activeDrag.item.stats_5m.latest_outcome]
                        : formatLatencyMs(activeDrag.item.stats_5m.current_latency_us)}
                    </Text>
                  </Group>
                </Paper>
              </Box>
            ) : <Box />
          }
        </Transition>
      </Portal>
    </>
  )
}
