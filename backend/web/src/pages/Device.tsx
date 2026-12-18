import { useState } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Activity, LoaderCircle, MessageSquare, Music2, Pencil, Terminal, Trash2 } from 'lucide-react'
import { api, devicesKey, errorText, messagesKey } from '../api'
import type { Device, Session } from '../api'
import { agentAPI, connectionKey } from '../agent-api'
import { Battery, Connection, DeviceIcon, desktops, helpers } from '../device-ui'
import { BrowserExtensionSection, DeviceOperations, SSHSection } from '../agent-ui'
import { RDPSection } from '../rdp-ui'
import { isDeviceProbeEligibleClient } from '../services/probes'
import { deviceChatPath, deviceMusicPath, deviceProbePath, deviceTerminalPath, useRouter } from '../app/router'

const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' })

/** Standalone Device Detail page (`/devices/:id`) with zero `dialog.showModal` (Stage 2 B01). */
export function DevicePage({
  device,
  devices,
  session,
  notice,
}: {
  device: Device
  devices: Device[]
  session: Session
  notice?: string | null
}) {
  const { navigate } = useRouter()
  const client = useQueryClient()
  const [editingName, setEditingName] = useState<string | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)

  const rename = useMutation({
    mutationFn: (value: string) => api.renameDevice(device.id, value, session.csrf_token),
    onSuccess: async result => {
      await client.cancelQueries({ queryKey: devicesKey })
      client.setQueryData<Awaited<ReturnType<typeof api.devices>>>(devicesKey, current => current && ({
        ...current,
        devices: current.devices.map(item => item.id === result.id ? { ...item, name: result.name } : item),
      }))
      setEditingName(null)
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
      navigate('/', { replace: true })
    },
  })

  const canDelete = device.conn_state !== 'online'
  const terminalOnline = device.conn_state === 'online' || device.conn_state === 'unstable'
  const isMusicSupported = !device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'android')
  const probeEligibility = isDeviceProbeEligibleClient(device)

  return (
    <div className="page-scroll">
      <div className="page-container">
        {notice && <div className="route-notice-banner" role="status">{notice}</div>}

        <header className="page-header-card">
          <div className="detail-device">
            <DeviceIcon device={device} />
            <div className="detail-device-name">
              {editingName === null ? (
                <div className="agent-actions">
                  <h1>{device.name}</h1>
                  <button
                    type="button"
                    className="icon-button"
                    title="重命名设备"
                    aria-label="重命名设备"
                    onClick={() => setEditingName(device.name)}
                  >
                    <Pencil size={15} />
                  </button>
                </div>
              ) : (
                <form
                  onSubmit={e => {
                    e.preventDefault()
                    if (!rename.isPending && editingName.trim()) rename.mutate(editingName)
                  }}
                >
                  <div className="agent-actions">
                    <input
                      autoFocus
                      aria-label="设备名称"
                      value={editingName}
                      disabled={rename.isPending}
                      onChange={e => setEditingName(Array.from(e.target.value).slice(0, 80).join(''))}
                    />
                    <button type="submit" className="text-button" disabled={rename.isPending || !editingName.trim()}>保存</button>
                    <button type="button" className="text-button" disabled={rename.isPending} onClick={() => { rename.reset(); setEditingName(null) }}>取消</button>
                  </div>
                  {rename.isError && <p className="inline-error" role="alert">{errorText(rename.error)}</p>}
                </form>
              )}
              <p>{device.os_version} · {device.arch} · ID: <code>{device.id}</code></p>
            </div>
          </div>

          <div className="page-header-actions">
            <button type="button" className="primary-button" onClick={() => navigate(deviceChatPath(device.id))}>
              <MessageSquare size={15} aria-hidden="true" /> 对话
            </button>
            {probeEligibility.eligible && (
              <button type="button" className="secondary-button" onClick={() => navigate(deviceProbePath(device.id))}>
                <Activity size={15} aria-hidden="true" /> 网络探针
              </button>
            )}
            {isMusicSupported && (
              <button type="button" className="secondary-button" onClick={() => navigate(deviceMusicPath(device.id))}>
                <Music2 size={15} aria-hidden="true" /> 音乐
              </button>
            )}
            {!device.is_demo && (
              <button
                type="button"
                className="secondary-button"
                disabled={!terminalOnline}
                title={terminalOnline ? '打开独立远程终端页面' : '设备离线，暂不可打开终端'}
                onClick={() => navigate(deviceTerminalPath(device.id, device.platform === 'windows' ? 'powershell' : 'sh'))}
              >
                <Terminal size={15} aria-hidden="true" /> 终端
              </button>
            )}
          </div>
        </header>

        <section className="page-section-card">
          <h2>基本信息</h2>
          <dl className="details-list">
            <div><dt>连接状态</dt><dd><Connection state={device.conn_state} /></dd></div>
            <div><dt>电量</dt><dd><Battery device={device} />{device.battery_pct === null && '不适用'}</dd></div>
            <div><dt>{device.platform === 'android' ? '屏幕' : '桌面'}</dt><dd>{desktops[device.desktop_state]}</dd></div>
            <div><dt>{device.platform === 'android' ? '无障碍执行器' : '执行器'}</dt><dd>{helpers[device.helper_state]}</dd></div>
            <div><dt>架构</dt><dd>{device.arch}</dd></div>
            <div><dt>分组</dt><dd>{device.group || '未分组'}</dd></div>
            <div><dt>最后在线</dt><dd>{device.last_seen_at ? dateFormat.format(device.last_seen_at) : '—'}</dd></div>
            <div>
              <dt>网络探针</dt>
              <dd>
                {probeEligibility.eligible
                  ? (
                    <button type="button" className="text-button" onClick={() => navigate(deviceProbePath(device.id))}>
                      {device.probe?.enabled ? '已开启 · 查看网络质量' : '未开启 · 前往配置'}
                    </button>
                  )
                  : <span>{probeEligibility.reason}</span>}
              </dd>
            </div>
            {!device.is_demo && (device.platform === 'windows' || device.platform === 'linux' || device.platform === 'android') && (
              <div>
                <dt>执行策略</dt>
                <dd>
                  <button
                    type="button"
                    className={'policy-toggle' + (device.auto_approve ? ' is-auto' : '')}
                    disabled={policy.isPending}
                    onClick={() => policy.mutate(!device.auto_approve)}
                  >
                    {device.auto_approve ? '免确认全自动执行' : '敏感操作需确认'}
                  </button>
                </dd>
              </div>
            )}
            {device.is_demo && <div><dt>设备来源</dt><dd>模拟设备</dd></div>}
          </dl>
        </section>

        {!device.is_demo && device.platform === 'windows' && (
          <div className="page-section-card"><BrowserExtensionSection device={device} session={session} /></div>
        )}
        {!device.is_demo && device.platform === 'windows' && (
          <div className="page-section-card"><RDPSection device={device} session={session} /></div>
        )}
        {!device.is_demo && device.ssh_managed && (
          <div className="page-section-card"><SSHSection device={device} devices={devices} session={session} /></div>
        )}
        {!device.is_demo && !device.ssh_managed && (
          <div className="page-section-card"><DeviceOperations device={device} session={session} /></div>
        )}

        <section className="page-section-card">
          <h2>危险操作</h2>
          {!canDelete && <p className="settings-hint">设备当前在线，请先断开连接或吊销凭证后再删除。</p>}
          {confirmDelete ? (
            <div className="agent-confirm">
              <p>确定要永久删除「{device.name}」吗？该设备的所有聊天记录、任务历史、探针历史与本地附件将被彻底清除，无法恢复。</p>
              {removeDevice.isError && <p className="inline-error" role="alert">{errorText(removeDevice.error)}</p>}
              <div className="agent-actions">
                <button type="button" className="danger-button" disabled={removeDevice.isPending || !canDelete} onClick={() => removeDevice.mutate()}>
                  {removeDevice.isPending ? <><LoaderCircle size={14} className="spin" /> 正在删除…</> : <><Trash2 size={14} /> 确认删除</>}
                </button>
                <button type="button" className="secondary-button" disabled={removeDevice.isPending} onClick={() => setConfirmDelete(false)}>取消</button>
              </div>
            </div>
          ) : (
            <button
              type="button"
              className="danger-outline-button"
              disabled={!canDelete || removeDevice.isPending}
              onClick={() => setConfirmDelete(true)}
            >
              <Trash2 size={14} aria-hidden="true" /> 删除设备
            </button>
          )}
        </section>
      </div>
    </div>
  )
}
