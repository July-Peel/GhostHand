import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertCircle, ChevronDown, Download, RefreshCw } from 'lucide-react'
import { agentAPI, browserExtensionKey, connectionKey, sshKey } from './agent-api'
import type { OperationKind, PendingHostKey, SSHAuthKind } from './agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from './api'
import type { Device, Session } from './api'
import { connections } from './device-ui'
import {
  MfAlert,
  MfBadge,
  MfButton,
  MfInput,
  MfModal,
  MfPasswordInput,
  MfSelect,
  MfSpinner,
  MfTextarea,
} from './ui/Primitives'
import { notifications } from './ui/Toast'

const formatDate = (time: number) => new Date(time).toLocaleString('zh-CN', { dateStyle: 'short', timeStyle: 'medium' })
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }

export function BrowserExtensionSection({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const key = browserExtensionKey(device.id)
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  const [confirmUninstallOpen, setConfirmUninstallOpen] = useState(false)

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
  const tone: 'ok' | 'warn' | 'muted' = online && !status.isFetching && !status.isError
    ? data?.connected ? 'ok' : installed || leftovers ? 'warn' : 'muted'
    : 'muted'

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>Chrome 插件</span>
          <MfBadge size="sm" dot tone={tone}>{summary}</MfBadge>
        </div>
        <button
          type="button"
          className="mf-icon-btn sm ghost"
          disabled={!online || status.isFetching || change.isPending}
          onClick={() => void status.refetch()}
          aria-label="刷新 Chrome 插件状态"
        >
          <RefreshCw size={14} className={status.isFetching ? 'mf-spin' : ''} />
        </button>
      </div>

      <div className="flex flex-wrap items-center gap-2">
        <MfButton
          size="sm"
          loading={change.isPending && change.variables === 'install'}
          disabled={busy || installed || locked || device.helper_state !== 'ready'}
          onClick={() => change.mutate('install')}
        >
          {installed ? '已安装' : '安装插件'}
        </MfButton>
        <MfButton
          variant="danger"
          size="sm"
          loading={change.isPending && change.variables === 'uninstall'}
          disabled={busy || (!installed && !leftovers)}
          onClick={() => setConfirmUninstallOpen(true)}
        >
          卸载
        </MfButton>
      </div>

      {online && !installed && locked && (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>请先解锁桌面后再安装</div>
      )}
      {online && !installed && !locked && device.helper_state !== 'ready' && (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>等待执行器就绪</div>
      )}
      {online && status.isError && <MfAlert tone="danger">{errorText(status.error)}</MfAlert>}
      {data?.error && online && !status.isFetching && !status.isError && (
        <div className="text-[12px]" style={{ color: 'var(--mf-danger-fg)' }}>{data.error}</div>
      )}
      {change.isError && <MfAlert tone="danger">{errorText(change.error)}</MfAlert>}

      <MfModal
        opened={confirmUninstallOpen}
        onClose={() => setConfirmUninstallOpen(false)}
        title="卸载 Chrome 插件"
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
            确认卸载该设备上的 GhostHand Chrome 扩展并清理注册表？
          </p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setConfirmUninstallOpen(false)}>取消</MfButton>
            <MfButton
              size="sm"
              variant="danger-solid"
              loading={change.isPending && change.variables === 'uninstall'}
              onClick={() => {
                setConfirmUninstallOpen(false)
                change.mutate('uninstall')
              }}
            >
              确认卸载
            </MfButton>
          </div>
        </div>
      </MfModal>
    </div>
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
        <MfAlert tone="danger" icon={<AlertCircle size={15} />}>
          {errorText(error)}
        </MfAlert>
      )}
      {pending && data && !status.isError ? (
        <MfAlert tone="warn" title="确认主机指纹" key={pending.generation}>
          <div className="flex flex-col gap-2 mt-1">
            <div className="text-[12px]">
              <code
                className="rounded-[5px] px-1.5 py-0.5"
                style={{ background: 'var(--mf-card)', color: 'var(--mf-ink)', fontFamily: 'var(--mf-mono)' }}
              >
                {data.username}@{data.host}:{data.port}
              </code>
            </div>
            <pre
              className="m-0 overflow-x-auto rounded-[8px] px-2.5 py-2 text-[11.5px]"
              style={{ background: 'var(--mf-card)', color: 'var(--mf-ink)', fontFamily: 'var(--mf-mono)' }}
            >
              {pending.host_key_fp}
            </pre>
            <div className="flex items-center gap-2">
              <MfButton size="xs" variant="primary" disabled={busy || status.isFetching} onClick={() => action.mutate(pending)}>
                信任并连接
              </MfButton>
              <MfButton size="xs" variant="ghost" disabled={busy} onClick={() => action.mutate('disconnect')}>
                取消
              </MfButton>
            </div>
          </div>
        </MfAlert>
      ) : !error && waiting ? (
        <div className="flex items-center gap-2">
          <MfSpinner size={14} />
          <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
            {phase === 'reconnecting' && data?.keep_connected
              ? data.retry_at && data.retry_at > Date.now()
                ? 'SSH 已断开，将于 ' + new Date(data.retry_at).toLocaleTimeString() + ' 第 ' + (data.retry_count || 1) + ' 次重连'
                : 'SSH 已断开，等待发起节点在线后自动重连…'
              : '正在建立 SSH 连接…'}
          </span>
        </div>
      ) : !error && reason ? (
        <MfAlert tone="danger" icon={<AlertCircle size={15} />}>
          {sshErrors[reason] ?? reason}
        </MfAlert>
      ) : !error && !data?.enabled && !phase && action.data?.phase === 'awaiting_host_key' ? (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{action.data.message}</div>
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
  const [port, setPort] = useState<string>('22')
  const [username, setUsername] = useState('')
  const [authKind, setAuthKind] = useState<SSHAuthKind>('password')
  const [secret, setSecret] = useState('')
  const [hostAgentID, setHostAgentID] = useState('')
  const [editingInit, setEditingInit] = useState(false)
  const [editOpen, setEditOpen] = useState(false)

  const data = status.data
  useEffect(() => {
    if (!data || editingInit) return
    setEditingInit(true)
    setHost(data.host)
    setPort(String(data.port))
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
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>SSH 连接</span>
        {data && (
          <div className="flex items-center gap-2">
            <MfButton
              size="sm"
              loading={action.isPending && action.variables !== 'disconnect'}
              disabled={busy}
              onClick={() => action.mutate('connect')}
            >
              {device.conn_state === 'online' || device.conn_state === 'unstable' ? '重连' : '连接'}
            </MfButton>
            <MfButton
              size="sm"
              variant="ghost"
              loading={action.isPending && action.variables === 'disconnect'}
              disabled={busy || !(data.enabled || data.keep_connected || data.phase === 'connecting' || data.phase === 'authenticating')}
              onClick={() => action.mutate('disconnect')}
            >
              断开
            </MfButton>
          </div>
        )}
      </div>

      {status.isPending && <MfSpinner size={15} />}
      <SSHFeedback connection={connection} busy={busy} />

      {data && (
        <>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 text-[12.5px]">
            <div className="flex items-center gap-1.5 min-w-0">
              <span style={{ color: 'var(--mf-muted)' }}>地址</span>
              <code
                className="rounded-[6px] px-1.5 py-0.5 text-[11.5px] truncate"
                style={{ background: 'var(--mf-card-subtle)', color: 'var(--mf-ink)', fontFamily: 'var(--mf-mono)' }}
              >
                {data.username}@{data.host}:{data.port}
              </code>
            </div>
            <div className="flex items-center gap-1.5 min-w-0">
              <span style={{ color: 'var(--mf-muted)' }}>发起节点</span>
              <span style={{ color: 'var(--mf-ink)' }}>
                {data.host_agent_id ? (data.host_agent_name || data.host_agent_id) : '服务端直连'}
              </span>
            </div>
          </div>
          {data.enabled && data.sftp_available === false && (
            <MfAlert tone="warn">目标未通过 SFTP 检查。终端和命令仍可使用，请检查远端文件子系统。</MfAlert>
          )}
          {data.host_key_fp && (
            <div className="flex items-center gap-1.5 text-[12.5px] min-w-0">
              <span className="flex-none" style={{ color: 'var(--mf-muted)' }}>指纹</span>
              <code
                className="rounded-[6px] px-1.5 py-0.5 text-[11.5px] break-all"
                style={{ background: 'var(--mf-card-subtle)', color: 'var(--mf-ink)', fontFamily: 'var(--mf-mono)' }}
              >
                {data.host_key_fp}
              </code>
            </div>
          )}

          <div
            className="overflow-hidden rounded-[12px] border"
            style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
          >
            <button
              type="button"
              className="flex w-full cursor-pointer items-center justify-between border-0 bg-transparent px-3.5 py-2.5 text-left text-[12.5px] font-medium"
              style={{ color: 'var(--mf-ink)' }}
              aria-expanded={editOpen}
              onClick={() => setEditOpen(v => !v)}
            >
              <span>编辑配置与凭据</span>
              <ChevronDown
                size={15}
                style={{
                  color: 'var(--mf-muted)',
                  transform: editOpen ? 'rotate(180deg)' : undefined,
                  transition: 'transform 0.16s ease',
                }}
              />
            </button>
            {editOpen && (
              <div className="border-t px-3.5 py-3" style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}>
                <form onSubmit={e => { e.preventDefault(); if (!busy) save.mutate() }}>
                  <div className="flex flex-col gap-3">
                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <MfInput label="主机地址" value={host} onChange={e => setHost(e.currentTarget.value)} required />
                      <MfInput
                        type="number"
                        label="端口"
                        min={1}
                        max={65535}
                        value={port}
                        onChange={e => setPort(e.currentTarget.value)}
                        required
                      />
                    </div>
                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <MfInput label="用户名" value={username} onChange={e => setUsername(e.currentTarget.value)} required />
                      <MfSelect
                        label="认证方式"
                        value={authKind}
                        onChange={e => setAuthKind(e.currentTarget.value as SSHAuthKind)}
                        options={[
                          { value: 'password', label: '密码' },
                          { value: 'private_key', label: 'SSH 私钥' },
                        ]}
                      />
                    </div>
                    {authKind === 'password' ? (
                      <MfPasswordInput
                        label="新密码"
                        placeholder="留空保持不变"
                        autoComplete="new-password"
                        value={secret}
                        onChange={e => setSecret(e.currentTarget.value)}
                      />
                    ) : (
                      <MfTextarea
                        label="新私钥"
                        placeholder="留空保持不变"
                        rows={3}
                        value={secret}
                        onChange={e => setSecret(e.currentTarget.value)}
                      />
                    )}
                    <MfSelect
                      label="发起节点"
                      value={hostAgentID}
                      onChange={e => setHostAgentID(e.currentTarget.value)}
                      options={[
                        { value: '', label: '服务端直连' },
                        ...hostAgents.map(agent => ({
                          value: agent.id,
                          label: `${agent.name}（${connections[agent.conn_state]} · ${platformLabels[agent.platform]}）`,
                        })),
                      ]}
                    />
                    {save.isError && <MfAlert tone="danger">{errorText(save.error)}</MfAlert>}
                    <div className="flex justify-end">
                      <MfButton size="sm" variant="primary" type="submit" loading={save.isPending} disabled={busy || !host.trim() || !username.trim()}>
                        保存配置
                      </MfButton>
                    </div>
                  </div>
                </form>
              </div>
            )}
          </div>
        </>
      )}
    </div>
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

type ConfirmOpKind = 'revoke' | 'agent.rollback' | 'agent.uninstall' | 'device.reboot' | 'clear'

export function DeviceOperations({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const key = connectionKey(device.id)
  const [hours, setHours] = useState<string>('4')
  const [confirmKind, setConfirmKind] = useState<ConfirmOpKind | null>(null)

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

  const confirmConfig = confirmKind
    ? {
        'agent.uninstall': { title: '卸载节点', body: '节点将删除服务、程序及本地配置，需重新安装配对。', danger: true },
        'device.reboot': { title: '重启手机', body: `确定重启「${device.name}」？`, danger: false },
        'clear': { title: '清除运维记录', body: '将清除已结束的运维记录与日志。', danger: true },
        'revoke': { title: '吊销凭证', body: '将立即断开设备，需重新配对或恢复接入。', danger: true },
        'agent.rollback': { title: '回滚版本', body: '将重启 Core 并恢复上一版本。', danger: false },
      }[confirmKind]
    : null

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>远程运维</span>
          {data?.version && <MfBadge size="sm" tone="muted">Core {data.version}</MfBadge>}
        </div>
        {data?.revoked && (
          <div className="flex items-center gap-2">
            <MfBadge size="sm" tone="danger">凭证已吊销</MfBadge>
            <MfButton size="xs" variant="ok" disabled={action.isPending} onClick={() => action.mutate('restore')}>
              恢复接入
            </MfButton>
          </div>
        )}
      </div>

      {history.isPending && <MfSpinner size={15} />}
      {history.isError && (
        <MfAlert tone="danger">
          <div className="flex items-center justify-between gap-2">
            <span className="text-[12.5px]">{errorText(history.error)}</span>
            <MfButton size="xs" variant="ghost" onClick={() => void history.refetch()}>重试</MfButton>
          </div>
        </MfAlert>
      )}

      <div className="flex flex-wrap items-center gap-2">
        <div className="relative flex w-[84px] items-center">
          <input
            type="number"
            min={1}
            max={168}
            aria-label="日志小时数"
            value={hours}
            onChange={e => setHours(e.currentTarget.value)}
            className="mf-field-input !min-h-[29px] !py-1 !pl-2.5 !pr-6 !text-[12px] tabular-nums"
          />
          <span
            className="pointer-events-none absolute right-2.5 text-[11.5px]"
            style={{ color: 'var(--mf-muted)' }}
          >
            h
          </span>
        </div>
        <MfButton size="sm" disabled={busy || outstanding('log.collect')} onClick={() => action.mutate('log.collect')}>
          拉取日志
        </MfButton>
        {supportsMaintenance && (
          <MfButton
            size="sm"
            loading={updatePending || (action.isPending && action.variables === 'agent.update')}
            disabled={busy || !data?.can_update || !online || maintenancePending || outstanding('agent.restart') || outstanding('agent.rollback')}
            onClick={() => action.mutate('agent.update')}
          >
            {android ? '升级 Core' : '升级节点'}
          </MfButton>
        )}
        <MfButton size="sm" disabled={busy || maintenancePending || outstanding('agent.restart')} onClick={() => action.mutate('agent.restart')}>
          重启 Core
        </MfButton>
        {(device.platform === 'windows' || android) && (
          <MfButton size="sm" disabled={busy || maintenancePending || outstanding('helper.restart')} onClick={() => action.mutate('helper.restart')}>
            {android ? '重启 APK' : '重启执行器'}
          </MfButton>
        )}
        {android && (
          <>
            <MfButton size="sm" disabled={busy || !online || !data?.can_update || maintenancePending} onClick={() => action.mutate('android.apk_update')}>
              升级 APK
            </MfButton>
            <MfButton size="sm" disabled={busy || !online || outstanding('device.wake')} onClick={() => action.mutate('device.wake')}>
              唤醒
            </MfButton>
            <MfButton size="sm" disabled={busy || !online || outstanding('device.screen_off')} onClick={() => action.mutate('device.screen_off')}>
              熄屏
            </MfButton>
            <MfButton
              size="sm"
              disabled={busy || !online || maintenancePending}
              style={{ background: 'var(--mf-warn-bg)', color: 'var(--mf-warn-fg)', borderColor: 'transparent' }}
              onClick={() => setConfirmKind('device.reboot')}
            >
              重启手机
            </MfButton>
          </>
        )}
        {device.platform === 'windows' && (
          <MfButton size="sm" disabled={busy || updatePending || outstanding('agent.rollback')} onClick={() => setConfirmKind('agent.rollback')}>
            回滚
          </MfButton>
        )}
        <MfButton size="sm" variant="danger" disabled={busy} onClick={() => setConfirmKind('revoke')}>
          吊销
        </MfButton>
        {supportsMaintenance && (
          <MfButton
            size="sm"
            variant="danger"
            disabled={busy || !data?.can_uninstall || data.operations.some(op => operationPending(op.state))}
            onClick={() => setConfirmKind('agent.uninstall')}
          >
            卸载
          </MfButton>
        )}
        {hasClearableOperations && (
          <MfButton size="sm" variant="ghost" disabled={action.isPending} onClick={() => setConfirmKind('clear')}>
            清除记录
          </MfButton>
        )}
      </div>

      {action.isError && <MfAlert tone="danger">{errorText(action.error)}</MfAlert>}

      {data && data.operations.length > 0 && (
        <div className="flex flex-col gap-1.5">
          {data.operations.map(op => {
            const stateTone: 'ok' | 'danger' | 'info' | 'muted' = op.state === 'succeeded'
              ? 'ok'
              : op.state === 'failed'
                ? 'danger'
                : operationPending(op.state)
                  ? 'info'
                  : 'muted'
            return (
              <div key={op.id} className="mf-card-subtle !py-2 !px-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2 min-w-0">
                    <span className="text-[12.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                      {operationNames[op.kind]}
                    </span>
                    <MfBadge size="sm" tone={stateTone}>
                      {op.kind === 'agent.uninstall' && op.state === 'succeeded' ? '已接管清理' : operationStates[op.state]}
                    </MfBadge>
                    {op.detail && (op.state === 'failed' || op.state === 'unknown' || op.kind === 'agent.update' || op.kind === 'android.apk_update') && (
                      <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{op.detail}</span>
                    )}
                  </div>
                  <div className="flex items-center gap-2.5">
                    <span className="text-[12px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                      {formatDate(op.finished_at ?? op.created_at)}
                    </span>
                    {op.log_available && (
                      <a
                        href={agentAPI.logURL(device.id, op.id)}
                        className="inline-flex items-center gap-1 text-[12px] font-medium hover:underline"
                        style={{ color: 'var(--mf-accent)' }}
                      >
                        <Download size={12} />
                        日志
                      </a>
                    )}
                  </div>
                </div>
              </div>
            )
          })}
        </div>
      )}

      <MfModal
        opened={confirmConfig !== null}
        onClose={() => setConfirmKind(null)}
        title={confirmConfig?.title}
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>{confirmConfig?.body}</p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setConfirmKind(null)}>取消</MfButton>
            <MfButton
              size="sm"
              variant={confirmConfig?.danger ? 'danger-solid' : 'primary'}
              loading={action.isPending}
              onClick={() => {
                const target = confirmKind
                setConfirmKind(null)
                if (target) action.mutate(target)
              }}
            >
              确认
            </MfButton>
          </div>
        </div>
      </MfModal>
    </div>
  )
}
