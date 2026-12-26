import { useState } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import {
  ActionIcon,
  Alert,
  Badge,
  Button,
  Card,
  Code,
  Container,
  Group,
  SimpleGrid,
  Stack,
  Switch,
  Text,
  TextInput,
  Title,
} from '@mantine/core'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import { AlertCircle, Check, Pencil, Trash2, X } from 'lucide-react'
import { api, devicesKey, errorText, messagesKey } from '../api'
import type { Device, Session } from '../api'
import { agentAPI, connectionKey } from '../agent-api'
import { Battery, Connection, DeviceIcon, desktops, helpers } from '../device-ui'
import { BrowserExtensionSection, DeviceOperations, SSHSection } from '../agent-ui'
import { RDPSection } from '../rdp-ui'
import { isDeviceProbeEligibleClient } from '../services/probes'
import { deviceProbePath, useRouter } from '../app/router'

const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' })

function InfoRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <Stack gap={2}>
      <Text size="xs" c="dimmed">{label}</Text>
      <div>{children}</div>
    </Stack>
  )
}

export function DevicePage({
  device,
  devices,
  session,
}: {
  device: Device
  devices: Device[]
  session: Session
}) {
  const { navigate } = useRouter()
  const client = useQueryClient()
  const [editingName, setEditingName] = useState<string | null>(null)

  const rename = useMutation({
    mutationFn: (value: string) => api.renameDevice(device.id, value, session.csrf_token),
    onSuccess: async result => {
      await client.cancelQueries({ queryKey: devicesKey })
      client.setQueryData<Awaited<ReturnType<typeof api.devices>>>(devicesKey, current => current && ({
        ...current,
        devices: current.devices.map(item => item.id === result.id ? { ...item, name: result.name } : item),
      }))
      setEditingName(null)
      notifications.show({ message: '已重命名', color: 'teal' })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })

  const policy = useMutation({
    mutationFn: (autoApprove: boolean) => api.setDevicePolicy(device.id, autoApprove, session.csrf_token),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: devicesKey })
      void client.invalidateQueries({ queryKey: messagesKey(device.id) })
    },
  })

  const removeDevice = useMutation({
    mutationFn: () => agentAPI.deleteDevice(device.id, session.csrf_token),
    onSuccess: () => {
      client.removeQueries({ queryKey: messagesKey(device.id) })
      client.removeQueries({ queryKey: connectionKey(device.id) })
      void client.invalidateQueries({ queryKey: devicesKey })
      notifications.show({ message: `已删除「${device.name}」`, color: 'teal' })
      navigate('/', { replace: true })
    },
  })

  const canDelete = device.conn_state !== 'online'
  const probeEligibility = isDeviceProbeEligibleClient(device)

  function openDeleteConfirm() {
    modals.openConfirmModal({
      title: `删除「${device.name}」`,
      children: (
        <Text size="sm">
          将永久清除该设备的所有聊天记录、任务历史、探针数据与附件，无法恢复。
        </Text>
      ),
      labels: { confirm: '确认删除', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => removeDevice.mutate(),
    })
  }

  return (
    <Container size="md" py={{ base: 'md', sm: 'lg' }} px={{ base: 'sm', sm: 'md' }}>
      <Stack gap="md">
        <Card padding="md">
          <Group justify="space-between" align="flex-start" wrap="wrap" gap="sm">
            <Group gap="sm" wrap="nowrap" flex={1} miw={0}>
              <DeviceIcon device={device} size="lg" />
              <Stack gap={2} flex={1} miw={0}>
                {editingName === null ? (
                  <Group gap={6} wrap="nowrap">
                    <Title order={4} lineClamp={1}>{device.name}</Title>
                    <ActionIcon variant="subtle" color="gray" size="sm" aria-label="重命名" onClick={() => setEditingName(device.name)}>
                      <Pencil size={14} />
                    </ActionIcon>
                  </Group>
                ) : (
                  <form
                    onSubmit={e => {
                      e.preventDefault()
                      if (!rename.isPending && editingName.trim()) rename.mutate(editingName)
                    }}
                  >
                    <Group gap={6} wrap="nowrap">
                      <TextInput
                        size="xs"
                        autoFocus
                        aria-label="设备名称"
                        value={editingName}
                        disabled={rename.isPending}
                        onChange={e => setEditingName(Array.from(e.currentTarget.value).slice(0, 80).join(''))}
                      />
                      <ActionIcon type="submit" size="sm" variant="filled" loading={rename.isPending} disabled={!editingName.trim()} aria-label="保存">
                        <Check size={14} />
                      </ActionIcon>
                      <ActionIcon type="button" size="sm" variant="subtle" color="gray" disabled={rename.isPending} onClick={() => { rename.reset(); setEditingName(null) }} aria-label="取消">
                        <X size={14} />
                      </ActionIcon>
                    </Group>
                    {rename.isError && <Text size="xs" c="red" mt={4}>{errorText(rename.error)}</Text>}
                  </form>
                )}
                <Group gap={6} wrap="wrap">
                  <Text size="xs" c="dimmed">{device.os_version} · {device.arch}</Text>
                  <Code fz="xs">{device.id}</Code>
                </Group>
              </Stack>
            </Group>
            <Connection state={device.conn_state} />
          </Group>
        </Card>

        <Card padding="md">
          <Stack gap="md">
            <SimpleGrid cols={{ base: 2, sm: 3 }} spacing="md">
              <InfoRow label="电量">
                {device.battery_pct !== null ? <Battery device={device} /> : <Text size="sm" c="dimmed">—</Text>}
              </InfoRow>
              <InfoRow label={device.platform === 'android' ? '屏幕' : '桌面'}>
                <Text size="sm">{desktops[device.desktop_state]}</Text>
              </InfoRow>
              <InfoRow label={device.platform === 'android' ? '无障碍执行器' : '执行器'}>
                <Text size="sm">{helpers[device.helper_state]}</Text>
              </InfoRow>
              <InfoRow label="分组">
                <Text size="sm">{device.group || '未分组'}</Text>
              </InfoRow>
              <InfoRow label="最后在线">
                <Text size="sm" className="tabular-nums">
                  {device.last_seen_at ? dateFormat.format(device.last_seen_at) : '—'}
                </Text>
              </InfoRow>
              <InfoRow label="网络探针">
                {probeEligibility.eligible ? (
                  <Button variant="subtle" size="compact-xs" px={0} onClick={() => navigate(deviceProbePath(device.id))}>
                    {device.probe?.enabled ? '已开启' : '未开启'}
                  </Button>
                ) : (
                  <Text size="sm" c="dimmed">不支持</Text>
                )}
              </InfoRow>
            </SimpleGrid>

            {!device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'linux' || device.platform === 'android') && (
              <Switch
                label="免确认自动执行"
                checked={device.auto_approve}
                disabled={policy.isPending}
                onChange={e => policy.mutate(e.currentTarget.checked)}
              />
            )}

            {device.is_demo && <Badge variant="outline" color="gray" w="fit-content">模拟设备</Badge>}
          </Stack>
        </Card>

        {!device.is_demo && device.platform === 'windows' && (
          <Card padding="md"><BrowserExtensionSection device={device} session={session} /></Card>
        )}
        {!device.is_demo && device.platform === 'windows' && (
          <Card padding="md"><RDPSection device={device} session={session} /></Card>
        )}
        {!device.is_demo && device.ssh_managed && (
          <Card padding="md"><SSHSection device={device} devices={devices} session={session} /></Card>
        )}
        {!device.is_demo && !device.ssh_managed && (
          <Card padding="md"><DeviceOperations device={device} session={session} /></Card>
        )}

        <Card padding="md">
          <Group justify="space-between" align="center" wrap="wrap" gap="sm">
            <Stack gap={2}>
              <Text fw={600} size="sm">删除设备</Text>
              {!canDelete && <Text size="xs" c="dimmed">需先断开连接或吊销凭证</Text>}
            </Stack>
            <Button
              color="red"
              variant="light"
              size="xs"
              leftSection={<Trash2 size={14} />}
              disabled={!canDelete || removeDevice.isPending}
              loading={removeDevice.isPending}
              onClick={openDeleteConfirm}
            >
              删除设备
            </Button>
          </Group>
          {removeDevice.isError && (
            <Alert mt="sm" color="red" icon={<AlertCircle size={15} />} variant="light">
              {errorText(removeDevice.error)}
            </Alert>
          )}
        </Card>
      </Stack>
    </Container>
  )
}
