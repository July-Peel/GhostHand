import { useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  ActionIcon,
  Alert,
  Badge,
  Box,
  Button,
  Checkbox,
  Code,
  ColorInput,
  Group,
  Loader,
  NumberInput,
  Paper,
  Select,
  SimpleGrid,
  Stack,
  Text,
  TextInput,
  Tooltip,
} from '@mantine/core'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import { Pencil, Plus, Trash2 } from 'lucide-react'
import { devicesKey, errorText } from '../../api'
import {
  formatEndpoint,
  probePresetsKey,
  probeService,
  ProbeServerUnsupportedError,
} from '../../services/probes'
import type { ProbeFamily, ProbeTargetPreset, ProbeTargetPresetInput } from '../../services/probes'
import { isDevMockEnabled, setDevMockEnabled } from '../../mocks/probes'

const PRESET_COLORS = [
  '#38bdf8',
  '#fb923c',
  '#facc15',
  '#34d399',
  '#c084fc',
  '#f472b6',
  '#60a5fa',
  '#a3e635',
]

export function ProbePresetSettings({
  csrf,
  onDirty,
  onToggleMock,
}: {
  csrf: string
  onDirty: (dirty: boolean) => void
  onToggleMock: () => void
}) {
  const client = useQueryClient()
  const [mockOn, setMockOn] = useState(isDevMockEnabled)
  const [editing, setEditing] = useState<'closed' | 'create' | ProbeTargetPreset>('closed')
  const [formError, setFormError] = useState('')

  const [label, setLabel] = useState('')
  const [host, setHost] = useState('')
  const [port, setPort] = useState<number | string>(443)
  const [family, setFamily] = useState<ProbeFamily>('auto')
  const [intervalSec, setIntervalSec] = useState<number | string>(15)
  const [timeoutMs, setTimeoutMs] = useState<number | string>(2000)
  const [color, setColor] = useState(PRESET_COLORS[0])

  const query = useQuery({
    queryKey: probePresetsKey,
    queryFn: ({ signal }) => probeService.listPresets(signal),
    retry: false,
  })

  const presets = query.data ?? []

  function openCreate() {
    setFormError('')
    setLabel('')
    setHost('')
    setPort(443)
    setFamily('auto')
    setIntervalSec(15)
    setTimeoutMs(2000)
    setColor(PRESET_COLORS[presets.length % PRESET_COLORS.length])
    setEditing('create')
    onDirty(true)
  }

  function openEdit(preset: ProbeTargetPreset) {
    setFormError('')
    setLabel(preset.label)
    setHost(preset.host)
    setPort(preset.port)
    setFamily(preset.family)
    setIntervalSec(Math.max(5, Math.round(preset.interval_ms / 1000)))
    setTimeoutMs(preset.timeout_ms)
    setColor(preset.color || PRESET_COLORS[0])
    setEditing(preset)
    onDirty(true)
  }

  function closeEditor() {
    setEditing('closed')
    setFormError('')
    onDirty(false)
  }

  const createMut = useMutation({
    mutationFn: (input: ProbeTargetPresetInput) => probeService.createPreset(input, csrf),
    onSuccess: () => {
      closeEditor()
      notifications.show({ message: '已添加到全局 TCPing 库', color: 'teal' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
    },
    onError: err => setFormError(errorText(err)),
  })

  const updateMut = useMutation({
    mutationFn: ({ id, input }: { id: string; input: ProbeTargetPresetInput }) =>
      probeService.updatePreset(id, input, csrf),
    onSuccess: () => {
      closeEditor()
      notifications.show({ message: '已更新并同步至绑定设备', color: 'teal' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: ['probe-config'] })
      void client.invalidateQueries({ queryKey: ['probe-series'] })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => setFormError(errorText(err)),
  })

  const deleteMut = useMutation({
    mutationFn: (id: string) => probeService.deletePreset(id, csrf),
    onSuccess: () => {
      notifications.show({ message: '已删除全局目标', color: 'teal' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: ['probe-config'] })
      void client.invalidateQueries({ queryKey: ['probe-series'] })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => notifications.show({ message: errorText(err), color: 'red' }),
  })

  const busy = createMut.isPending || updateMut.isPending || deleteMut.isPending

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setFormError('')
    const trimmedLabel = label.trim()
    const trimmedHost = host.trim()
    const portNum = Number(port)
    const intervalNum = Math.round(Number(intervalSec) * 1000)
    const timeoutNum = Math.round(Number(timeoutMs))

    if (!trimmedLabel) {
      setFormError('请输入目标名称。')
      return
    }
    if (!trimmedHost) {
      setFormError('请输入主机或 IP。')
      return
    }
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
      setFormError('端口须为 1–65535。')
      return
    }
    if (!Number.isFinite(intervalNum) || intervalNum < 5000 || intervalNum > 3600000) {
      setFormError('检测周期须为 5–3600 秒。')
      return
    }
    if (!Number.isFinite(timeoutNum) || timeoutNum < 250 || timeoutNum > 10000 || timeoutNum >= intervalNum) {
      setFormError('超时须为 250–10000 ms 且小于检测周期。')
      return
    }

    const payload: ProbeTargetPresetInput = {
      label: trimmedLabel,
      host: trimmedHost,
      port: portNum,
      family,
      interval_ms: intervalNum,
      timeout_ms: timeoutNum,
      color,
    }
    if (editing === 'create') {
      createMut.mutate(payload)
    } else if (editing !== 'closed') {
      updateMut.mutate({ id: editing.preset_id, input: payload })
    }
  }

  function confirmDelete(preset: ProbeTargetPreset) {
    modals.openConfirmModal({
      title: `删除「${preset.label}」`,
      children: <Text size="sm">已绑定的 {preset.bound_devices} 台设备将停止探测此目标，并删除其历史记录。</Text>,
      labels: { confirm: '确认删除', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => deleteMut.mutate(preset.preset_id),
    })
  }

  return (
    <Stack gap="md">
      <Group justify="space-between" wrap="wrap" gap="xs">
        <Text fw={600} size="sm">全局 TCPing 目标库</Text>
        <Button size="xs" leftSection={<Plus size={14} />} disabled={busy || editing === 'create'} onClick={openCreate}>
          添加目标
        </Button>
      </Group>

      {editing !== 'closed' && (
        <Paper withBorder p="md" radius="md">
          <form onSubmit={handleSubmit}>
            <Stack gap="sm">
              <Text fw={600} size="sm">{editing === 'create' ? '新增全局目标' : `编辑：${editing.label}`}</Text>
              <SimpleGrid cols={{ base: 1, sm: 3 }} spacing="xs">
                <TextInput size="xs" label="名称" placeholder="广州联通" maxLength={80} required value={label} onChange={e => setLabel(e.currentTarget.value)} />
                <TextInput size="xs" label="主机 / IP" placeholder="223.5.5.5" maxLength={253} required value={host} onChange={e => setHost(e.currentTarget.value)} />
                <NumberInput size="xs" label="TCP 端口" min={1} max={65535} required value={port} onChange={setPort} />
                <Select
                  size="xs"
                  label="地址族"
                  value={family}
                  onChange={v => v && setFamily(v as ProbeFamily)}
                  data={[
                    { value: 'auto', label: '自动' },
                    { value: 'ipv4', label: 'IPv4' },
                    { value: 'ipv6', label: 'IPv6' },
                  ]}
                />
                <NumberInput size="xs" label="周期 (秒)" min={5} max={3600} value={intervalSec} onChange={setIntervalSec} />
                <NumberInput size="xs" label="超时 (ms)" min={250} max={10000} value={timeoutMs} onChange={setTimeoutMs} />
              </SimpleGrid>

              <ColorInput
                size="xs"
                label="曲线颜色"
                swatches={PRESET_COLORS}
                value={color}
                onChange={setColor}
                maw={220}
              />

              {formError && <Alert color="red" variant="light" py={6}>{formError}</Alert>}

              <Group justify="flex-end" gap="xs">
                <Button size="xs" variant="default" onClick={closeEditor} disabled={busy}>取消</Button>
                <Button size="xs" type="submit" loading={busy}>保存</Button>
              </Group>
            </Stack>
          </form>
        </Paper>
      )}

      {query.isPending && <Loader size="xs" />}
      {query.error instanceof ProbeServerUnsupportedError && (
        <Alert color="yellow" variant="light">当前服务端暂不支持全局 TCPing 目标库</Alert>
      )}
      {query.isError && !(query.error instanceof ProbeServerUnsupportedError) && (
        <Alert color="red" variant="light">{errorText(query.error)}</Alert>
      )}

      {!query.isPending && !query.isError && presets.length === 0 && (
        <Text size="sm" c="dimmed" ta="center" py="md">暂无全局目标</Text>
      )}

      {presets.length > 0 && (
        <Stack gap="xs">
          {presets.map(preset => (
            <Paper key={preset.preset_id} withBorder p="xs" radius="sm">
              <Group justify="space-between" wrap="wrap" gap="xs">
                <Group gap="xs" miw={0} flex={1}>
                  <Box w={10} h={10} style={{ borderRadius: '50%', background: preset.color, flexShrink: 0 }} />
                  <Text size="sm" fw={600}>{preset.label}</Text>
                  <Code fz="xs">{formatEndpoint(preset.host, preset.port)}</Code>
                  <Badge size="xs" variant="default">{preset.family.toUpperCase()}</Badge>
                  <Text size="xs" c="dimmed" className="tabular-nums">
                    {Math.round(preset.interval_ms / 1000)}s · {preset.bound_devices} 台设备
                  </Text>
                </Group>
                <Group gap={4}>
                  <Tooltip label="编辑">
                    <ActionIcon size="sm" variant="subtle" color="gray" disabled={busy} onClick={() => openEdit(preset)}>
                      <Pencil size={14} />
                    </ActionIcon>
                  </Tooltip>
                  <Tooltip label="删除">
                    <ActionIcon size="sm" variant="subtle" color="red" disabled={busy} onClick={() => confirmDelete(preset)}>
                      <Trash2 size={14} />
                    </ActionIcon>
                  </Tooltip>
                </Group>
              </Group>
            </Paper>
          ))}
        </Stack>
      )}

      {import.meta.env.DEV && (
        <Checkbox
          size="xs"
          label="开发模式 Mock 夹具"
          checked={mockOn}
          onChange={e => {
            const next = e.currentTarget.checked
            setMockOn(next)
            setDevMockEnabled(next)
            onToggleMock()
          }}
        />
      )}
    </Stack>
  )
}
