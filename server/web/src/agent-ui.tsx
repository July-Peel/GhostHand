import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Accordion,
  ActionIcon,
  Alert,
  Anchor,
  Badge,
  Button,
  Code,
  Group,
  Loader,
  NumberInput,
  Paper,
  PasswordInput,
  Select,
  SimpleGrid,
  Stack,
  Text,
  Textarea,
  TextInput,
} from '@mantine/core'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import { AlertCircle, Download, RefreshCw } from 'lucide-react'
import { agentAPI, browserExtensionKey, connectionKey, sshKey } from './agent-api'
import type { OperationKind, PendingHostKey, SSHAuthKind } from './agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from './api'
import type { Device, Session } from './api'
import { connectionColors, connections } from './device-ui'

const formatDate = (time: number) => new Date(time).toLocaleString('zh-CN', { dateStyle: 'short', timeStyle: 'medium' })
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }

export function BrowserExtensionSection({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const key = browserExtensionKey(device.id)
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  const status = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => agentAPI.browserExtension(device.id, signal),
    enabled: online,
    gcTime: 0,
    retry: false,
    refetchOnMount: 'always',
  })
  const change = useMutation({
    mutationFn: (action: 'install' | 'uninstall') => agentAPI.changeBrowserExtension(device.id, action, session.csrf_token),
    onSuccess: data => {
      client.setQueryData(key, data)
      if (data.message) notifications.show({ message: data.message, color: 'teal' })
    },
    onSettled: () => client.invalidateQueries({ queryKey: key }),
  })

  const data = status.data
  const installed = !!(data?.installed || data?.connected)
  const leftovers = !!(data?.registered || data?.bundle_present)
  const busy = !online || !data || status.isFetching || status.isError || change.isPending
  const locked = device.desktop_state !== 'unlocked'
  const summary = !online ? '设备离线'
    : status.isFetching ? '检测中…'
    : status.isError || !data ? '状态不可用'
    : data.connected ? `已连接 v${data.version}`
    : installed ? '已安装（未连接）'
    : data.registered || data.bundle_present ? '存在残留' : '未安装'
  const tone = online && !status.isFetching && !status.isError
    ? data?.connected ? 'teal' : installed || leftovers ? 'yellow' : 'gray'
    : 'gray'

  function confirmUninstall() {
    modals.openConfirmModal({
      title: '卸载 Chrome 插件',
      children: <Text size="sm">确认卸载该设备上的 GhostHand Chrome 扩展并清理注册表？</Text>,
      labels: { confirm: '确认卸载', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => change.mutate('uninstall'),
    })
  }

  return (
    <Stack gap="sm">
      <Group justify="space-between" wrap="wrap" gap="xs">
        <Group gap="xs">
          <Text fw={600} size="sm">Chrome 插件</Text>
          <Badge size="xs" variant="dot" color={tone}>{summary}</Badge>
        </Group>
        <ActionIcon
          variant="subtle"
          color="gray"
          size="sm"
          disabled={!online || status.isFetching || change.isPending}
          onClick={() => void status.refetch()}
          aria-label="刷新 Chrome 插件状态"
        >
          <RefreshCw size={14} />
        </ActionIcon>
      </Group>

      <Group gap="xs" wrap="wrap">
        <Button
          variant="default"
          size="xs"
          loading={change.isPending && change.variables === 'install'}
          disabled={busy || installed || locked || device.helper_state !== 'ready'}
          onClick={() => change.mutate('install')}
        >
          {installed ? '已安装' : '安装插件'}
        </Button>
        <Button
          variant="light"
          color="red"
          size="xs"
          loading={change.isPending && change.variables === 'uninstall'}
          disabled={busy || (!installed && !leftovers)}
          onClick={confirmUninstall}
        >
          卸载
        </Button>
      </Group>

      {online && !installed && locked && <Text size="xs" c="dimmed">请先解锁桌面后再安装</Text>}
      {online && !installed && !locked && device.helper_state !== 'ready' && <Text size="xs" c="dimmed">等待执行器就绪</Text>}
      {online && status.isError && <Alert color="red" variant="light">{errorText(status.error)}</Alert>}
      {data?.error && online && !status.isFetching && !status.isError && <Text size="xs" c="red">{data.error}</Text>}
      {change.isError && <Alert color="red" variant="light">{errorText(change.error)}</Alert>}
    </Stack>
  )
}

export function useSSHConnection(device: Device, session: Session) {
  const client = useQueryClient()
  const key = sshKey(device.id)
  const status = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => agentAPI.sshStatus(device.id, signal),
    enabled: !!device.ssh_managed,
    refetchInterval: query => {
      const current = query.state.data
      return current?.phase === 'connecting' || current?.phase === 'authenticating' ||
        (current?.keep_connected && !current.enabled) ? 2500 : false
    },
    refetchOnMount: 'always',
  })
  const action = useMutation({
    mutationFn: async (operation: 'connect' | 'disconnect' | PendingHostKey) => {
      if (operation === 'disconnect') {
        await agentAPI.disconnectSSH(device.id, session.csrf_token)
        return null
      }
      if (operation !== 'connect') await agentAPI.confirmSSHKey(device.id, operation, session.csrf_token)
      return agentAPI.reconnectSSH(device.id, session.csrf_token)
    },
    onSettled: () => Promise.all([
      client.invalidateQueries({ queryKey: devicesKey }),
      client.invalidateQueries({ queryKey: key }),
    ]),
  })
  return { status, action }
}

const sshErrors: Record<string, string> = {
  E_SSH_HOST_KEY_UNCONFIRMED: 'SSH 主机指纹尚未确认，请重新连接。',
  E_SSH_HOST_KEY_MISMATCH: 'SSH 主机指纹已变化，连接已阻止。',
  E_TOOL_ARGUMENTS: 'SSH 连接配置无效，请检查地址、端口、用户名和认证方式。',
  E_SSH_AUTH_FAILED: 'SSH 认证失败，请检查凭据。',
  E_SSH_PRIVATE_KEY_INVALID: 'SSH 私钥格式无效。',
  E_SSH_KEEPALIVE_TIMEOUT: 'SSH 连接超时。',
  E_SSH_KEX_UNSUPPORTED: 'SSH 双方没有共同支持的协商算法，请检查节点和目标主机版本。',
  E_SSH_LOCAL_SETUP: '发起节点无法启动 SSH 工具或创建临时凭据，请检查 OpenSSH 安装和临时目录权限。',
  E_SSH_RELAY_UNSUPPORTED: '请升级发起节点的 Windows 或 Linux Agent 以支持 SSH 中转。',
  E_SSH_REMOTE_FAILED: 'SSH 已认证，但目标未能完成系统信息探测，请检查 Shell 权限及 uname 命令。',
  E_SSH_DISCONNECTED: 'SSH 连接已中断。',
}

export function SSHFeedback({ connection, busy }: { connection: ReturnType<typeof useSSHConnection>; busy: boolean }) {
  const { status, action } = connection
  const data = status.data
  const pending = data?.pending_host_key
  const phase = data?.phase
  const waiting = phase === 'connecting' || phase === 'authenticating' || phase === 'reconnecting'
  const error = status.error || ((action.variables === 'disconnect' || (!data?.enabled && !data?.keep_connected)) && action.error)
  const reason = data?.last_error
  if (action.isPending) return null
  return (
    <>
      {error && (
        <Alert color="red" variant="light" icon={<AlertCircle size={15} />}>
          {errorText(error)}
        </Alert>
      )}
      {pending && data && !status.isError ? (
        <Alert color="yellow" variant="light" title="确认主机指纹" key={pending.generation}>
          <Stack gap="xs">
            <Text size="xs">
              <Code fz="xs">{data.username}@{data.host}:{data.port}</Code>
            </Text>
            <Code block fz="xs">{pending.host_key_fp}</Code>
            <Group gap="xs">
              <Button size="compact-xs" disabled={busy || status.isFetching} onClick={() => action.mutate(pending)}>
                信任并连接
              </Button>
              <Button size="compact-xs" variant="subtle" color="gray" disabled={busy} onClick={() => action.mutate('disconnect')}>
                取消
              </Button>
            </Group>
          </Stack>
        </Alert>
      ) : !error && waiting ? (
        <Group gap="xs">
          <Loader size="xs" />
          <Text size="xs" c="dimmed">
            {phase === 'reconnecting' && data?.keep_connected
              ? data.retry_at && data.retry_at > Date.now()
                ? 'SSH 已断开，将于 ' + new Date(data.retry_at).toLocaleTimeString() + ' 第 ' + (data.retry_count || 1) + ' 次重连'
                : 'SSH 已断开，等待发起节点在线后自动重连…'
              : '正在建立 SSH 连接…'}
          </Text>
        </Group>
      ) : !error && reason ? (
        <Alert color="red" variant="light" icon={<AlertCircle size={15} />}>
          {sshErrors[reason] ?? reason}
        </Alert>
      ) : !error && !data?.enabled && !phase && action.data?.phase === 'awaiting_host_key' ? (
        <Text size="xs" c="dimmed">{action.data.message}</Text>
      ) : null}
    </>
  )
}

export function SSHSection({ device, devices, session }: { device: Device; devices: Device[]; session: Session }) {
  const client = useQueryClient()
  const key = sshKey(device.id)
  const connection = useSSHConnection(device, session)
  const { status, action } = connection
  const hostAgents = devices.filter(d => (d.platform === 'linux' || d.platform === 'windows') && !d.is_demo && !d.revoked && !d.ssh_managed && d.id !== FREE_CHAT_ID && d.id !== device.id)
  const [host, setHost] = useState('')
  const [port, setPort] = useState<number | string>(22)
  const [username, setUsername] = useState('')
  const [authKind, setAuthKind] = useState<SSHAuthKind>('password')
  const [secret, setSecret] = useState('')
  const [hostAgentID, setHostAgentID] = useState('')
  const [editingInit, setEditingInit] = useState(false)

  const data = status.data
  useEffect(() => {
    if (!data || editingInit) return
    setEditingInit(true)
    setHost(data.host)
    setPort(data.port)
    setUsername(data.username)
    setAuthKind(data.auth_kind)
    setHostAgentID(data.host_agent_id)
  }, [data, editingInit])

  const save = useMutation({
    mutationFn: () => {
      const portNum = Number(port)
      return agentAPI.updateSSH(device.id, {
        host: host.trim(),
        port: Number.isFinite(portNum) && portNum > 0 ? portNum : 22,
        username: username.trim(),
        auth_kind: authKind,
        secret,
        host_agent_id: hostAgentID,
      }, session.csrf_token)
    },
    onSuccess: () => {
      setSecret('')
      action.reset()
      notifications.show({ message: 'SSH 配置已保存', color: 'teal' })
      void client.invalidateQueries({ queryKey: key })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })
  const busy = action.isPending || save.isPending || !!device.revoked

  return (
    <Stack gap="sm">
      <Group justify="space-between" wrap="wrap" gap="xs">
        <Text fw={600} size="sm">SSH 连接</Text>
        {data && (
          <Group gap="xs">
            <Button
              size="xs"
              variant="default"
              loading={action.isPending && action.variables !== 'disconnect'}
              disabled={busy}
              onClick={() => action.mutate('connect')}
            >
              {device.conn_state === 'online' || device.conn_state === 'unstable' ? '重连' : '连接'}
            </Button>
            <Button
              size="xs"
              variant="subtle"
              color="gray"
              loading={action.isPending && action.variables === 'disconnect'}
              disabled={busy || !(data.enabled || data.keep_connected || data.phase === 'connecting' || data.phase === 'authenticating')}
              onClick={() => action.mutate('disconnect')}
            >
              断开
            </Button>
          </Group>
        )}
      </Group>

      {status.isPending && <Loader size="xs" />}
      <SSHFeedback connection={connection} busy={busy} />

      {data && (
        <>
          <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
            <Group gap={6}><Text size="xs" c="dimmed">地址</Text><Code fz="xs">{data.username}@{data.host}:{data.port}</Code></Group>
            <Group gap={6}><Text size="xs" c="dimmed">发起节点</Text><Text size="xs">{data.host_agent_id ? (data.host_agent_name || data.host_agent_id) : '服务端直连'}</Text></Group>
          </SimpleGrid>
          {data.enabled && data.sftp_available === false && (
            <Alert color="yellow" variant="light">目标未通过 SFTP 检查。终端和命令仍可使用，请检查远端文件子系统。</Alert>
          )}
          {data.host_key_fp && (
            <Group gap={6}><Text size="xs" c="dimmed">指纹</Text><Code fz="xs">{data.host_key_fp}</Code></Group>
          )}

          <Accordion variant="separated" radius="sm">
            <Accordion.Item value="ssh-edit">
              <Accordion.Control>
                <Text size="xs" fw={500}>编辑配置与凭据</Text>
              </Accordion.Control>
              <Accordion.Panel>
                <form onSubmit={e => { e.preventDefault(); if (!busy) save.mutate() }}>
                  <Stack gap="xs">
                    <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
                      <TextInput size="xs" label="主机地址" value={host} onChange={e => setHost(e.currentTarget.value)} required />
                      <NumberInput size="xs" label="端口" min={1} max={65535} value={port} onChange={setPort} required />
                    </SimpleGrid>
                    <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
                      <TextInput size="xs" label="用户名" value={username} onChange={e => setUsername(e.currentTarget.value)} required />
                      <Select
                        size="xs"
                        label="认证方式"
                        value={authKind}
                        onChange={v => v && setAuthKind(v as SSHAuthKind)}
                        data={[
                          { value: 'password', label: '密码' },
                          { value: 'private_key', label: 'SSH 私钥' },
                        ]}
                      />
                    </SimpleGrid>
                    {authKind === 'password' ? (
                      <PasswordInput size="xs" label="新密码" placeholder="留空保持不变" autoComplete="new-password" value={secret} onChange={e => setSecret(e.currentTarget.value)} />
                    ) : (
                      <Textarea size="xs" label="新私钥" placeholder="留空保持不变" minRows={3} value={secret} onChange={e => setSecret(e.currentTarget.value)} />
                    )}
                    <Select
                      size="xs"
                      label="发起节点"
                      value={hostAgentID}
                      onChange={v => setHostAgentID(v ?? '')}
                      data={[
                        { value: '', label: '服务端直连' },
                        ...hostAgents.map(agent => ({
                          value: agent.id,
                          label: `${agent.name}（${connections[agent.conn_state]} · ${platformLabels[agent.platform]}）`,
                        })),
                      ]}
                    />
                    {save.isError && <Alert color="red" variant="light">{errorText(save.error)}</Alert>}
                    <Group justify="flex-end">
                      <Button size="xs" type="submit" loading={save.isPending} disabled={busy || !host.trim() || !username.trim()}>
                        保存配置
                      </Button>
                    </Group>
                  </Stack>
                </form>
              </Accordion.Panel>
            </Accordion.Item>
          </Accordion>
        </>
      )}
    </Stack>
  )
}

const operationNames: Record<OperationKind, string> = {
  'log.collect': '拉取日志',
  'agent.restart': '重启 Core',
  'helper.restart': '重启执行器',
  'agent.update': '升级节点',
  'agent.rollback': '回滚',
  'agent.uninstall': '卸载',
  'android.apk_update': '升级 APK',
  'device.reboot': '重启手机',
  'device.wake': '唤醒屏幕',
  'device.screen_off': '熄屏',
}

const operationStates = {
  queued: '待处理',
  accepted: '已接收',
  running: '执行中',
  succeeded: '已完成',
  failed: '失败',
  cancelled: '已取消',
  expired: '已过期',
  unknown: '待核实',
}

function operationPending(state: keyof typeof operationStates) {
  return state === 'queued' || state === 'accepted' || state === 'running'
}

export function DeviceOperations({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const key = connectionKey(device.id)
  const [hours, setHours] = useState<number | string>(4)
  const history = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => agentAPI.history(device.id, signal),
    refetchInterval: query => query.state.data?.operations.some(op => operationPending(op.state)) ? 5000 : false,
  })
  const action = useMutation({
    mutationFn: async (kind: OperationKind | 'revoke' | 'restore' | 'clear') => {
      if (kind === 'revoke') {
        await agentAPI.revoke(device.id, session.csrf_token)
      } else if (kind === 'restore') {
        await agentAPI.restore(device.id, session.csrf_token)
      } else if (kind === 'clear') {
        await agentAPI.clearOperations(device.id, session.csrf_token)
      } else {
        const h = Number(hours)
        await agentAPI.operate(device.id, kind, kind === 'log.collect' ? (Number.isFinite(h) ? h : 4) : undefined, session.csrf_token)
      }
    },
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: key })
    },
  })

  const data = history.data
  const outstanding = (kind: OperationKind) => data?.operations.some(op => op.kind === kind && operationPending(op.state))
  const uninstallPending = outstanding('agent.uninstall')
  const updatePending = outstanding('agent.update')
  const hasClearableOperations = Boolean(data?.operations.some(op => !operationPending(op.state)))
  const busy = action.isPending || !data || data.revoked || uninstallPending
  const android = device.platform === 'android'
  const supportsMaintenance = device.platform === 'windows' || device.platform === 'linux' || android
  const online = device.conn_state === 'online'
  const maintenancePending = updatePending || outstanding('android.apk_update') || outstanding('device.reboot')

  function confirmOp(kind: 'revoke' | 'agent.rollback' | 'agent.uninstall' | 'device.reboot' | 'clear') {
    const map = {
      'agent.uninstall': { title: '卸载节点', body: `节点将删除服务、程序及本地配置，需重新安装配对。`, color: 'red' },
      'device.reboot': { title: '重启手机', body: `确定重启「${device.name}」？`, color: 'orange' },
      'clear': { title: '清除运维记录', body: '将清除已结束的运维记录与日志。', color: 'red' },
      'revoke': { title: '吊销凭证', body: '将立即断开设备，需重新配对或恢复接入。', color: 'red' },
      'agent.rollback': { title: '回滚版本', body: '将重启 Core 并恢复上一版本。', color: 'orange' },
    }[kind]
    modals.openConfirmModal({
      title: map.title,
      children: <Text size="sm">{map.body}</Text>,
      labels: { confirm: '确认', cancel: '取消' },
      confirmProps: { color: map.color },
      onConfirm: () => action.mutate(kind),
    })
  }

  return (
    <Stack gap="sm">
      <Group justify="space-between" wrap="wrap" gap="xs">
        <Group gap="xs">
          <Text fw={600} size="sm">远程运维</Text>
          {data?.version && <Badge size="xs" variant="default">Core {data.version}</Badge>}
        </Group>
        {data?.revoked && (
          <Group gap="xs">
            <Badge size="xs" color="red">凭证已吊销</Badge>
            <Button size="compact-xs" variant="light" disabled={action.isPending} onClick={() => action.mutate('restore')}>
              恢复接入
            </Button>
          </Group>
        )}
      </Group>

      {history.isPending && <Loader size="xs" />}
      {history.isError && (
        <Alert color="red" variant="light">
          <Group justify="space-between">
            <Text size="xs">{errorText(history.error)}</Text>
            <Button size="compact-xs" variant="subtle" onClick={() => void history.refetch()}>重试</Button>
          </Group>
        </Alert>
      )}

      <Group gap="xs" wrap="wrap" align="flex-end">
        <NumberInput
          size="xs"
          w={90}
          min={1}
          max={168}
          suffix="h"
          aria-label="日志小时数"
          value={hours}
          onChange={setHours}
        />
        <Button size="xs" variant="default" disabled={busy || outstanding('log.collect')} onClick={() => action.mutate('log.collect')}>
          拉取日志
        </Button>
        {supportsMaintenance && (
          <Button
            size="xs"
            variant="default"
            loading={updatePending || (action.isPending && action.variables === 'agent.update')}
            disabled={busy || !data?.can_update || !online || maintenancePending || outstanding('agent.restart') || outstanding('agent.rollback')}
            onClick={() => action.mutate('agent.update')}
          >
            {android ? '升级 Core' : '升级节点'}
          </Button>
        )}
        <Button size="xs" variant="default" disabled={busy || maintenancePending || outstanding('agent.restart')} onClick={() => action.mutate('agent.restart')}>
          重启 Core
        </Button>
        {(device.platform === 'windows' || android) && (
          <Button size="xs" variant="default" disabled={busy || maintenancePending || outstanding('helper.restart')} onClick={() => action.mutate('helper.restart')}>
            {android ? '重启 APK' : '重启执行器'}
          </Button>
        )}
        {android && (
          <>
            <Button size="xs" variant="default" disabled={busy || !online || !data?.can_update || maintenancePending} onClick={() => action.mutate('android.apk_update')}>
              升级 APK
            </Button>
            <Button size="xs" variant="default" disabled={busy || !online || outstanding('device.wake')} onClick={() => action.mutate('device.wake')}>
              唤醒
            </Button>
            <Button size="xs" variant="default" disabled={busy || !online || outstanding('device.screen_off')} onClick={() => action.mutate('device.screen_off')}>
              熄屏
            </Button>
            <Button size="xs" variant="light" color="orange" disabled={busy || !online || maintenancePending} onClick={() => confirmOp('device.reboot')}>
              重启手机
            </Button>
          </>
        )}
        {device.platform === 'windows' && (
          <Button size="xs" variant="default" disabled={busy || updatePending || outstanding('agent.rollback')} onClick={() => confirmOp('agent.rollback')}>
            回滚
          </Button>
        )}
        <Button size="xs" variant="subtle" color="red" disabled={busy} onClick={() => confirmOp('revoke')}>
          吊销
        </Button>
        {supportsMaintenance && (
          <Button
            size="xs"
            variant="light"
            color="red"
            disabled={busy || !data?.can_uninstall || data.operations.some(op => operationPending(op.state))}
            onClick={() => confirmOp('agent.uninstall')}
          >
            卸载
          </Button>
        )}
        {hasClearableOperations && (
          <Button size="xs" variant="subtle" color="gray" disabled={action.isPending} onClick={() => confirmOp('clear')}>
            清除记录
          </Button>
        )}
      </Group>

      {action.isError && <Alert color="red" variant="light">{errorText(action.error)}</Alert>}

      {data && data.operations.length > 0 && (
        <Stack gap={6}>
          {data.operations.map(op => {
            const stateColor = op.state === 'succeeded' ? 'teal' : op.state === 'failed' ? 'red' : operationPending(op.state) ? 'indigo' : 'gray'
            return (
              <Paper key={op.id} withBorder p="xs" radius="sm">
                <Group justify="space-between" wrap="wrap" gap="xs">
                  <Group gap="xs">
                    <Text size="xs" fw={600}>{operationNames[op.kind]}</Text>
                    <Badge size="xs" color={stateColor}>
                      {op.kind === 'agent.uninstall' && op.state === 'succeeded' ? '已接管清理' : operationStates[op.state]}
                    </Badge>
                    {op.detail && (op.state === 'failed' || op.state === 'unknown' || op.kind === 'agent.update' || op.kind === 'android.apk_update') && (
                      <Text size="xs" c="dimmed">{op.detail}</Text>
                    )}
                  </Group>
                  <Group gap="xs">
                    <Text size="xs" c="dimmed" className="tabular-nums">{formatDate(op.finished_at ?? op.created_at)}</Text>
                    {op.log_available && (
                      <Anchor href={agentAPI.logURL(device.id, op.id)} size="xs">
                        <Group gap={3}><Download size={12} />日志</Group>
                      </Anchor>
                    )}
                  </Group>
                </Group>
              </Paper>
            )
          })}
        </Stack>
      )}
    </Stack>
  )
}
