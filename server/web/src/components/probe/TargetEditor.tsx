import { useState } from 'react'
import type { FormEvent } from 'react'
import { Alert, Button, Checkbox, Group, NumberInput, Paper, Select, SimpleGrid, Stack, Text, TextInput } from '@mantine/core'
import type { ProbeFamily, ProbeTarget, ProbeTargetMutationInput } from '../../services/probes'

export function TargetEditor({
  initial,
  expectedRevision,
  pending,
  error,
  onSubmit,
  onCancel,
}: {
  initial?: ProbeTarget
  expectedRevision: number
  pending: boolean
  error?: string | null
  onSubmit: (input: ProbeTargetMutationInput) => void
  onCancel: () => void
}) {
  const [label, setLabel] = useState(initial?.label ?? '')
  const [host, setHost] = useState(initial?.host ?? '')
  const [port, setPort] = useState<number | string>(initial?.port ?? 443)
  const [family, setFamily] = useState<ProbeFamily>(initial?.family ?? 'auto')
  const [intervalSec, setIntervalSec] = useState<number | string>(Math.round((initial?.interval_ms ?? 15000) / 1000))
  const [timeoutMs, setTimeoutMs] = useState<number | string>(initial?.timeout_ms ?? 2000)
  const [enabled, setEnabled] = useState(initial?.enabled ?? true)
  const [fieldError, setFieldError] = useState('')

  const willRetire = Boolean(
    initial && (
      host.trim().toLowerCase() !== initial.host ||
      Number(port) !== initial.port ||
      family !== initial.family ||
      Number(timeoutMs) !== initial.timeout_ms
    ),
  )

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setFieldError('')
    const trimmedLabel = label.trim()
    const trimmedHost = host.trim()
    const portNum = Number(port)
    const intervalMs = Math.round(Number(intervalSec) * 1000)
    const timeoutNum = Number(timeoutMs)

    if (!trimmedLabel || Array.from(trimmedLabel).length > 80) {
      setFieldError('名称须为 1–80 个字符。')
      return
    }
    if (!trimmedHost || trimmedHost.includes('://') || trimmedHost.includes('/') || /\s/.test(trimmedHost)) {
      setFieldError('请输入域名或 IP，不含协议或路径。')
      return
    }
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
      setFieldError('端口须为 1–65535 的整数。')
      return
    }
    if (!Number.isFinite(intervalMs) || intervalMs < 5000 || intervalMs > 3600000) {
      setFieldError('周期须为 5–3600 秒。')
      return
    }
    if (!Number.isInteger(timeoutNum) || timeoutNum < 250 || timeoutNum > 10000 || timeoutNum >= intervalMs) {
      setFieldError('超时须为 250–10000 ms 且小于周期。')
      return
    }

    onSubmit({
      expected_revision: expectedRevision,
      label: trimmedLabel,
      host: trimmedHost,
      port: portNum,
      family,
      interval_ms: intervalMs,
      timeout_ms: timeoutNum,
      enabled,
    })
  }

  return (
    <Paper withBorder p="md" radius="md">
      <form onSubmit={handleSubmit}>
        <Stack gap="sm">
          <Group justify="space-between">
            <Text fw={600} size="sm">{initial ? `编辑目标：${initial.label}` : '自定义 TCPing 目标'}</Text>
            <Button variant="subtle" size="compact-xs" color="gray" disabled={pending} onClick={onCancel}>收起</Button>
          </Group>

          <SimpleGrid cols={{ base: 1, sm: 3 }} spacing="xs">
            <TextInput size="xs" label="别名" placeholder="广州联通" maxLength={80} required value={label} onChange={e => setLabel(e.currentTarget.value)} />
            <TextInput size="xs" label="域名 / IP" placeholder="223.5.5.5" maxLength={253} required value={host} onChange={e => setHost(e.currentTarget.value)} />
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
            <NumberInput size="xs" label="周期 (秒)" min={5} max={3600} required value={intervalSec} onChange={setIntervalSec} />
            <NumberInput size="xs" label="超时 (ms)" min={250} max={10000} required value={timeoutMs} onChange={setTimeoutMs} />
          </SimpleGrid>

          <Checkbox size="xs" label="保存后立即启用" checked={enabled} onChange={e => setEnabled(e.currentTarget.checked)} />
          {willRetire && <Alert color="yellow" variant="light" py={6}><Text size="xs">修改地址/端口/地址族/超时将重建目标，原目标的历史记录会被清空。</Text></Alert>}
          {(fieldError || error) && <Alert color="red" variant="light" py={6}><Text size="xs">{fieldError || error}</Text></Alert>}

          <Group justify="flex-end" gap="xs">
            <Button size="xs" variant="default" disabled={pending} onClick={onCancel}>取消</Button>
            <Button size="xs" type="submit" loading={pending}>{initial ? '保存修改' : '添加目标'}</Button>
          </Group>
        </Stack>
      </form>
    </Paper>
  )
}
