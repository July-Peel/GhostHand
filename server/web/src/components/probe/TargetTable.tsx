import { ActionIcon, Badge, Box, Code, Group, Table, Text, Tooltip } from '@mantine/core'
import { Pause, Pencil, Play, Trash2 } from 'lucide-react'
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
    return <Text size="sm" c="dimmed" ta="center" py="md">暂无监测目标</Text>
  }

  return (
    <Table.ScrollContainer minWidth={620}>
      <Table highlightOnHover verticalSpacing="xs" horizontalSpacing="sm" fz="xs">
        <Table.Thead>
          <Table.Tr>
            <Table.Th>目标</Table.Th>
            <Table.Th>端点</Table.Th>
            <Table.Th>状态</Table.Th>
            <Table.Th ta="right">延迟</Table.Th>
            <Table.Th ta="right">5分超时</Table.Th>
            <Table.Th ta="right">样本</Table.Th>
            <Table.Th ta="right">操作</Table.Th>
          </Table.Tr>
        </Table.Thead>
        <Table.Tbody>
          {targets.map(target => {
            const selected = target.target_id === selectedTargetId
            const retired = target.retired_at !== null
            const s = target.stats_5m
            const isFail = s.latest_outcome !== null && s.latest_outcome !== 'ok'

            return (
              <Table.Tr
                key={target.target_id}
                onClick={() => onSelect(target.target_id)}
                style={{
                  cursor: 'pointer',
                  opacity: retired ? 0.6 : 1,
                  background: selected ? 'var(--mantine-color-indigo-light)' : undefined,
                }}
              >
                <Table.Td>
                  <Group gap={6} wrap="nowrap">
                    {target.color && (
                      <Box w={8} h={8} style={{ borderRadius: '50%', background: target.color, flexShrink: 0 }} />
                    )}
                    <Text size="xs" fw={600} truncate>{target.label}</Text>
                    {target.preset_id && !retired && <Badge size="xs" variant="default">全局</Badge>}
                    {retired && <Badge size="xs" color="gray">退役</Badge>}
                    {!retired && !target.enabled && <Badge size="xs" color="gray">停用</Badge>}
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
                  {!retired && (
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
                      <Tooltip label="退役">
                        <ActionIcon size="sm" variant="subtle" color="red" disabled={busy} onClick={() => onRetire(target)}>
                          <Trash2 size={13} />
                        </ActionIcon>
                      </Tooltip>
                    </Group>
                  )}
                </Table.Td>
              </Table.Tr>
            )
          })}
        </Table.Tbody>
      </Table>
    </Table.ScrollContainer>
  )
}
