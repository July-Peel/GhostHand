import {
  ActionIcon,
  Badge,
  Box,
  Button,
  Card,
  Divider,
  Group,
  Progress,
  SimpleGrid,
  Stack,
  Text,
  Tooltip,
  UnstyledButton,
} from '@mantine/core'
import { Activity, AlertTriangle, ArrowDown, ArrowUp, GripVertical, Info, MessageSquare } from 'lucide-react'
import type {
  Device,
  DeviceCardBarPoint,
  DeviceCardTargetSummary,
  DeviceProbeHostSnapshot,
  DeviceProbeSummary,
} from '../../api'
import { DeviceIdentity } from './DeviceIdentity'
import { StatusLine } from './StatusLine'
import { formatLatencyMs, formatRatePct, TCP_OUTCOME_LABELS } from '../../services/probes'
import { useProbeStore } from '../../state/probeStore'

const shortTime = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
const BAR_SLOT_COUNT = 22
const MAX_CARD_PROBES = 3

function formatBytesAuto(raw: string | number | null | undefined): string {
  if (raw === null || raw === undefined) return '—'
  const n = typeof raw === 'number' ? raw : Number(raw)
  if (!Number.isFinite(n) || n < 0) return '—'
  if (n >= 1024 ** 4) return `${(n / (1024 ** 4)).toFixed(2)} TB`
  if (n >= 1024 ** 3) return `${(n / (1024 ** 3)).toFixed(n >= 100 * 1024 ** 3 ? 1 : 2)} GB`
  if (n >= 1024 ** 2) return `${(n / (1024 ** 2)).toFixed(n >= 100 * 1024 ** 2 ? 1 : 2)} MB`
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${Math.round(n)} B`
}

function formatBytesPair(usedRaw: string | null | undefined, totalRaw: string | null | undefined): { pct: number | null; text: string } {
  if (!usedRaw || !totalRaw) return { pct: null, text: '—' }
  const used = Number(usedRaw)
  const total = Number(totalRaw)
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return { pct: null, text: '—' }
  const pct = Math.max(0, Math.min(100, (used / total) * 100))
  const unit = total >= 1024 ** 3 ? 'GB' : 'MB'
  const div = unit === 'GB' ? 1024 ** 3 : 1024 ** 2
  return {
    pct,
    text: `${(used / div).toFixed(1)} / ${(total / div).toFixed(1)} ${unit}`,
  }
}

function formatRateBps(bps: number | null | undefined): string {
  if (bps === null || bps === undefined || !Number.isFinite(bps) || bps < 0) return '0 B/s'
  const bytesPerSec = bps / 8
  if (bytesPerSec >= 1024 ** 3) return `${(bytesPerSec / (1024 ** 3)).toFixed(2)} GB/s`
  if (bytesPerSec >= 1024 ** 2) return `${(bytesPerSec / (1024 ** 2)).toFixed(1)} MB/s`
  if (bytesPerSec >= 1024) return `${(bytesPerSec / 1024).toFixed(1)} KB/s`
  return `${Math.round(bytesPerSec)} B/s`
}

function formatUptimeBadge(sec: number | null | undefined): string | null {
  if (sec === null || sec === undefined || !Number.isFinite(sec) || sec < 0) return null
  const days = Math.floor(sec / 86400)
  if (days >= 1) return `${days}天`
  const hours = Math.floor(sec / 3600)
  if (hours >= 1) return `${hours}小时`
  return `${Math.max(1, Math.floor(sec / 60))}分`
}

function barTone(bar: DeviceCardBarPoint | null): string {
  if (!bar) return 'empty'
  if (bar.outcome !== 'ok') return 'err'
  if (bar.latency_ms !== null && bar.latency_ms >= 180) return 'warn'
  return 'ok'
}

function HeartbeatBars({ bars }: { bars: DeviceCardBarPoint[] }) {
  const trimmed = bars.slice(-BAR_SLOT_COUNT)
  const padCount = Math.max(0, BAR_SLOT_COUNT - trimmed.length)
  const slots: (DeviceCardBarPoint | null)[] = [
    ...Array<null>(padCount).fill(null),
    ...trimmed,
  ]
  return (
    <span className="gh-hb-strip" aria-hidden="true">
      {slots.map((slot, i) => (
        <i key={i} className="gh-hb-bar" data-tone={barTone(slot)} />
      ))}
    </span>
  )
}

function HostMiniPanel({ host }: { host: DeviceProbeHostSnapshot }) {
  const cpuPct = host.cpu_pct !== null && Number.isFinite(host.cpu_pct)
    ? Math.max(0, Math.min(100, host.cpu_pct))
    : null
  const mem = formatBytesPair(host.mem_used_bytes, host.mem_total_bytes)
  const disk = formatBytesPair(host.disk_used_bytes, host.disk_total_bytes)

  return (
    <Stack gap={6}>
      <SimpleGrid cols={3} spacing="xs">
        <Stack gap={2}>
          <Group justify="space-between" gap={4}>
            <Text size="xs" c="dimmed">CPU</Text>
            <Text size="xs" fw={600} className="tabular-nums">
              {cpuPct !== null ? `${cpuPct.toFixed(cpuPct < 10 ? 1 : 0)}%` : '—'}
            </Text>
          </Group>
          <Progress size="xs" value={cpuPct ?? 0} color={(cpuPct ?? 0) > 85 ? 'red' : 'indigo'} />
        </Stack>

        <Stack gap={2}>
          <Group justify="space-between" gap={4}>
            <Text size="xs" c="dimmed">内存</Text>
            <Text size="xs" fw={600} className="tabular-nums">
              {mem.pct !== null ? `${Math.round(mem.pct)}%` : '—'}
            </Text>
          </Group>
          <Progress size="xs" value={mem.pct ?? 0} color={(mem.pct ?? 0) > 85 ? 'orange' : 'teal'} />
          <Text size="10px" c="dimmed" truncate className="tabular-nums">{mem.text}</Text>
        </Stack>

        <Stack gap={2}>
          <Group justify="space-between" gap={4}>
            <Text size="xs" c="dimmed">磁盘</Text>
            <Text size="xs" fw={600} className="tabular-nums">
              {disk.pct !== null ? `${Math.round(disk.pct)}%` : '—'}
            </Text>
          </Group>
          <Progress size="xs" value={disk.pct ?? 0} color={(disk.pct ?? 0) > 90 ? 'red' : 'blue'} />
          <Text size="10px" c="dimmed" truncate className="tabular-nums">{disk.text}</Text>
        </Stack>
      </SimpleGrid>

      <Group justify="space-between" gap="xs" className="tabular-nums">
        <Group gap={4} wrap="nowrap">
          <ArrowDown size={12} color="var(--mantine-color-teal-6)" />
          <Text size="xs" fw={500}>{formatRateBps(host.rx_bps)}</Text>
          <Text size="xs" c="dimmed">({formatBytesAuto(host.rx_total_bytes)})</Text>
        </Group>
        <Group gap={4} wrap="nowrap">
          <ArrowUp size={12} color="var(--mantine-color-blue-6)" />
          <Text size="xs" fw={500}>{formatRateBps(host.tx_bps)}</Text>
          <Text size="xs" c="dimmed">({formatBytesAuto(host.tx_total_bytes)})</Text>
        </Group>
      </Group>
    </Stack>
  )
}

export function DeviceCard({
  device,
  showGroup = false,
  focused,
  cardRef,
  draggable = false,
  isPlaceholder = false,
  isBlockedTarget = false,
  isOverlay = false,
  onOpenDetail,
  onOpenChat,
  onOpenProbe,
}: {
  device: Device
  showGroup?: boolean
  focused?: boolean
  cardRef?: (el: HTMLDivElement | null) => void
  draggable?: boolean
  isPlaceholder?: boolean
  isBlockedTarget?: boolean
  isOverlay?: boolean
  onOpenDetail: (device: Device) => void
  onOpenChat: (device: Device) => void
  onOpenProbe: (device: Device, targetId?: string | null, tab?: 'host' | 'latency') => void
}) {
  const liveSummary = useProbeStore(state => state.summaries[device.id])
  const liveHost = useProbeStore(state => state.hostSnapshots[device.id] ?? null)
  const probe: DeviceProbeSummary | undefined = liveSummary ?? device.probe
  const tcp = probe?.tcp_summary ?? null

  const effectiveHost: DeviceProbeHostSnapshot | null = (() => {
    if (!probe?.enabled || !probe.host_enabled) return null
    const candidates = [liveHost, probe.latest_host ?? null].filter(
      (h): h is DeviceProbeHostSnapshot => h !== null && h.revision === probe.revision,
    )
    if (candidates.length === 0) return probe.latest_host ?? null
    candidates.sort((a, b) => b.received_at - a.received_at)
    return candidates[0]
  })()

  const cardTargets: DeviceCardTargetSummary[] = (() => {
    if (probe?.targets && probe.targets.length > 0) return probe.targets
    if (tcp && tcp.representative_target_id) {
      return [{
        target_id: tcp.representative_target_id,
        label: tcp.representative_label || tcp.representative_endpoint || 'TCPing',
        endpoint: tcp.representative_endpoint || '',
        color: '#38bdf8',
        latest_outcome: tcp.latest_outcome,
        current_latency_us: tcp.current_latency_us,
        last_ok_latency_us: tcp.last_ok_latency_us,
        timeout_rate_pct: tcp.timeout_rate_pct,
        failure_rate_pct: tcp.failure_rate_pct,
        recent_bars: tcp.sparkline_ms.map((ms, idx) => ({
          ts: idx,
          outcome: ms !== null ? 'ok' : 'timeout',
          latency_ms: ms,
        })),
      }]
    }
    return []
  })()

  const visibleCardTargets = cardTargets.slice(0, MAX_CARD_PROBES)
  const isSSH = Boolean(device.ssh_managed)
  const subtitle = [showGroup && (device.group || '未分组'), device.os_version || device.arch].filter(Boolean).join(' · ')
  const isLegacyServer = probe === undefined
  const isLegacyAgent = !isSSH && !isLegacyServer && !probe.supported
  const canOpenProbe = !isSSH && !device.is_demo && !device.revoked && !isLegacyAgent
  const isStale = probe?.status === 'stale'
  const uptimeLabel = formatUptimeBadge(effectiveHost?.uptime_s)
  const hasAnyProbeContent = Boolean(effectiveHost) || visibleCardTargets.length > 0

  return (
    <Card
      ref={cardRef}
      padding="md"
      radius="md"
      withBorder
      shadow={isOverlay ? 'xl' : undefined}
      bg={isPlaceholder ? 'var(--mantine-color-indigo-light)' : undefined}
      bd={
        isPlaceholder
          ? '1.5px dashed var(--mantine-color-indigo-5)'
          : isBlockedTarget
            ? '1.5px solid var(--mantine-color-orange-5)'
            : focused && !isOverlay
              ? '1px solid var(--mantine-color-indigo-5)'
              : undefined
      }
      opacity={isPlaceholder ? 0.38 : device.revoked ? 0.72 : 1}
      data-device-card={isOverlay ? undefined : device.id}
      data-sortable-id={draggable && !isOverlay ? device.id : undefined}
      style={{
        display: 'flex',
        flexDirection: 'column',
        gap: 10,
        cursor: draggable && !isOverlay ? 'grab' : undefined,
        willChange: draggable && !isOverlay ? 'transform' : undefined,
        transition: 'border-color 150ms ease, opacity 150ms ease',
      }}
    >
      <Group justify="space-between" align="flex-start" wrap="nowrap" gap="sm">
        <Group wrap="nowrap" gap="sm" miw={0} flex={1}>
          <DeviceIdentity device={device} />
          <Box miw={0} flex={1}>
            <UnstyledButton
              className="device-card-name-btn"
              onClick={() => onOpenDetail(device)}
              style={{ maxWidth: '100%' }}
            >
              <Text fw={600} size="sm" truncate>{device.name}</Text>
            </UnstyledButton>
            <Text size="xs" c="dimmed" truncate title={subtitle}>{subtitle || '—'}</Text>
          </Box>
        </Group>

        <Group gap={4} wrap="nowrap" style={{ flexShrink: 0 }}>
          {uptimeLabel && <Badge size="xs" variant="light" color="teal">{uptimeLabel}</Badge>}
          {device.is_demo && <Badge size="xs" variant="outline" color="gray">模拟</Badge>}
          {draggable && (
            <Tooltip label="拖拽排序" disabled={isOverlay || isPlaceholder}>
              <ActionIcon
                size="xs"
                variant="subtle"
                color={isOverlay ? 'indigo' : 'gray'}
                data-drag-handle="true"
                aria-label={`拖拽排序 ${device.name}`}
                style={{ cursor: 'grab', touchAction: 'none' }}
              >
                <GripVertical size={14} />
              </ActionIcon>
            </Tooltip>
          )}
        </Group>
      </Group>

      <StatusLine device={device} />

      <Box flex={1} style={{ opacity: isStale ? 0.7 : 1 }}>
        {isSSH ? (
          <Text size="xs" c="dimmed">SSH 节点</Text>
        ) : isLegacyServer || isLegacyAgent ? (
          <Text size="xs" c="dimmed">暂不支持探针</Text>
        ) : !probe.enabled ? (
          <Group justify="space-between" gap="xs">
            <Text size="xs" c="dimmed">探针未开启</Text>
            <Button variant="subtle" size="compact-xs" onClick={() => onOpenProbe(device, null, 'latency')}>
              配置
            </Button>
          </Group>
        ) : probe.status === 'pending' && probe.reason === 'no_targets' && !effectiveHost ? (
          <Group justify="space-between" gap="xs">
            <Text size="xs" c="dimmed">未选监测目标</Text>
            <Button variant="subtle" size="compact-xs" onClick={() => onOpenProbe(device, null, 'latency')}>
              选择
            </Button>
          </Group>
        ) : hasAnyProbeContent ? (
          <Stack gap="xs">
            {effectiveHost && (
              <UnstyledButton onClick={() => onOpenProbe(device, null, 'host')} style={{ width: '100%' }}>
                <HostMiniPanel host={effectiveHost} />
              </UnstyledButton>
            )}

            {visibleCardTargets.length > 0 && (
              <Stack gap={4}>
                {visibleCardTargets.map(target => {
                  const abnormal = target.latest_outcome !== null && target.latest_outcome !== 'ok'
                  const lossPct = target.failure_rate_pct ?? target.timeout_rate_pct
                  const rttText = isStale
                    ? '过期'
                    : abnormal
                      ? TCP_OUTCOME_LABELS[target.latest_outcome!]
                      : target.current_latency_us !== null
                        ? `${Math.round(target.current_latency_us / 1000)} ms`
                        : target.last_ok_latency_us !== null
                          ? formatLatencyMs(target.last_ok_latency_us)
                          : '—'
                  return (
                    <UnstyledButton
                      key={target.target_id}
                      onClick={() => onOpenProbe(device, target.target_id, 'latency')}
                      title={`${target.label} (${target.endpoint})`}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        padding: '3px 6px',
                        borderRadius: 'var(--mantine-radius-sm)',
                        background: 'var(--mantine-color-default-hover)',
                      }}
                    >
                      <Text size="xs" truncate maw={84} fw={500}>{target.label}</Text>
                      <HeartbeatBars bars={target.recent_bars} />
                      <Group gap={4} wrap="nowrap" className="tabular-nums" style={{ flexShrink: 0 }}>
                        <Text size="xs" fw={600} c={abnormal ? 'red' : undefined}>{rttText}</Text>
                        {lossPct !== null && lossPct !== undefined && lossPct > 0 && (
                          <Text size="10px" c="orange">{Math.round(lossPct)}%</Text>
                        )}
                      </Group>
                    </UnstyledButton>
                  )
                })}
              </Stack>
            )}

            {isStale && probe.last_sample_at && (
              <Group gap={4} c="yellow">
                <AlertTriangle size={12} />
                <Text size="xs">数据过期 · {shortTime.format(probe.last_sample_at)}</Text>
              </Group>
            )}
            {!isStale && tcp && tcp.abnormal_target_count > 0 && cardTargets.length === 0 && (
              <Text size="xs" c="orange">
                5分超时率 {formatRatePct(tcp.timeout_rate_pct, tcp.timeout_n, tcp.connection_n)}
              </Text>
            )}
          </Stack>
        ) : (
          <Text size="xs" c="dimmed">等待采样…</Text>
        )}
      </Box>

      <Divider />

      <Group grow gap="xs">
        <Button variant="light" size="xs" leftSection={<MessageSquare size={14} />} onClick={() => onOpenChat(device)}>
          对话
        </Button>
        {canOpenProbe && (
          <Button variant="default" size="xs" leftSection={<Activity size={14} />} onClick={() => onOpenProbe(device, null, 'latency')}>
            探针
          </Button>
        )}
        <Button variant="subtle" color="gray" size="xs" leftSection={<Info size={14} />} onClick={() => onOpenDetail(device)}>
          详情
        </Button>
      </Group>
    </Card>
  )
}
