import { useState } from 'react'
import type { ReactNode } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { AlertCircle, Check, Pencil, Trash2, X } from 'lucide-react'
import { api, devicesKey, errorText, messagesKey } from '../api'
import type { Device, Session } from '../api'
import { agentAPI, connectionKey } from '../agent-api'
import { Battery, Connection, DeviceIcon, desktops, helpers } from '../device-ui'
import { BrowserExtensionSection, DeviceOperations, SSHSection } from '../agent-ui'
import { RDPSection } from '../rdp-ui'
import { isDeviceProbeEligibleClient } from '../services/probes'
import { deviceProbePath, useRouter } from '../app/router'
import { MfAlert, MfBadge, MfButton, MfInput, MfModal, MfSpinner, MfSwitch } from '../ui/Primitives'
import { notifications } from '../ui/Toast'

const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' })

function InfoRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-0.5 min-w-0">
      <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{label}</div>
      <div className="text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>{children}</div>
    </div>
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
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false)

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

  return (
    <div className="mx-auto w-full max-w-[920px] px-3 py-4 sm:px-5 sm:py-6">
      <div className="flex flex-col gap-4">
        <div className="mf-card">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="flex min-w-0 flex-1 items-center gap-3">
              <DeviceIcon device={device} size="lg" />
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                {editingName === null ? (
                  <div className="flex items-center gap-1.5 min-w-0">
                    <h2 className="m-0 truncate text-[17px] font-bold" style={{ color: 'var(--mf-ink)' }}>
                      {device.name}
                    </h2>
                    <button
                      type="button"
                      className="mf-icon-btn sm ghost"
                      aria-label="重命名"
                      onClick={() => setEditingName(device.name)}
                    >
                      <Pencil size={14} />
                    </button>
                  </div>
                ) : (
                  <form
                    onSubmit={e => {
                      e.preventDefault()
                      if (!rename.isPending && editingName.trim()) rename.mutate(editingName)
                    }}
                  >
                    <div className="flex items-center gap-1.5">
                      <div className="min-w-0 flex-1 max-w-[280px]">
                        <MfInput
                          autoFocus
                          aria-label="设备名称"
                          value={editingName}
                          disabled={rename.isPending}
                          className="!min-h-[30px] !py-1 !text-[13px]"
                          onChange={e => setEditingName(Array.from(e.currentTarget.value).slice(0, 80).join(''))}
                        />
                      </div>
                      <button
                        type="submit"
                        className="mf-icon-btn sm active"
                        disabled={rename.isPending || !editingName.trim()}
                        aria-label="保存"
                      >
                        {rename.isPending ? <MfSpinner size={13} /> : <Check size={14} />}
                      </button>
                      <button
                        type="button"
                        className="mf-icon-btn sm ghost"
                        disabled={rename.isPending}
                        onClick={() => { rename.reset(); setEditingName(null) }}
                        aria-label="取消"
                      >
                        <X size={14} />
                      </button>
                    </div>
                    {rename.isError && (
                      <div className="mt-1 text-[12px]" style={{ color: 'var(--mf-danger-fg)' }}>
                        {errorText(rename.error)}
                      </div>
                    )}
                  </form>
                )}
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
                    {device.os_version} · {device.arch}
                  </span>
                  <code
                    className="rounded-[6px] px-1.5 py-0.5 text-[11.5px]"
                    style={{
                      background: 'var(--mf-card-subtle)',
                      color: 'var(--mf-muted)',
                      fontFamily: 'var(--mf-mono)',
                    }}
                  >
                    {device.id}
                  </code>
                </div>
              </div>
            </div>
            <Connection state={device.conn_state} />
          </div>
        </div>

        <div className="mf-card">
          <div className="flex flex-col gap-4">
            <div className="grid grid-cols-2 gap-4 sm:grid-cols-3">
              <InfoRow label="电量">
                {device.battery_pct !== null
                  ? <Battery device={device} />
                  : <span style={{ color: 'var(--mf-muted)' }}>—</span>}
              </InfoRow>
              <InfoRow label={device.platform === 'android' ? '屏幕' : '桌面'}>
                <span>{desktops[device.desktop_state]}</span>
              </InfoRow>
              <InfoRow label={device.platform === 'android' ? '无障碍执行器' : '执行器'}>
                <span>{helpers[device.helper_state]}</span>
              </InfoRow>
              <InfoRow label="分组">
                <span>{device.group || '未分组'}</span>
              </InfoRow>
              <InfoRow label="最后在线">
                <span className="tabular-nums">
                  {device.last_seen_at ? dateFormat.format(device.last_seen_at) : '—'}
                </span>
              </InfoRow>
              <InfoRow label="网络探针">
                {probeEligibility.eligible ? (
                  <button
                    type="button"
                    className="cursor-pointer border-0 bg-transparent p-0 text-[13.5px] font-medium hover:underline"
                    style={{ color: 'var(--mf-accent)' }}
                    onClick={() => navigate(deviceProbePath(device.id))}
                  >
                    {device.probe?.enabled ? '已开启' : '未开启'}
                  </button>
                ) : (
                  <span style={{ color: 'var(--mf-muted)' }}>不支持</span>
                )}
              </InfoRow>
            </div>

            {!device.is_demo && !device.revoked && (device.platform === 'windows' || device.platform === 'linux' || device.platform === 'android') && (
              <div className="border-t pt-3" style={{ borderColor: 'var(--mf-border)' }}>
                <MfSwitch
                  label="免确认自动执行"
                  checked={device.auto_approve}
                  disabled={policy.isPending}
                  onChange={checked => policy.mutate(checked)}
                />
              </div>
            )}

            {device.is_demo && (
              <div>
                <MfBadge tone="muted">模拟设备</MfBadge>
              </div>
            )}
          </div>
        </div>

        {!device.is_demo && device.platform === 'windows' && (
          <div className="mf-card"><BrowserExtensionSection device={device} session={session} /></div>
        )}
        {!device.is_demo && device.platform === 'windows' && (
          <div className="mf-card"><RDPSection device={device} session={session} /></div>
        )}
        {!device.is_demo && device.ssh_managed && (
          <div className="mf-card"><SSHSection device={device} devices={devices} session={session} /></div>
        )}
        {!device.is_demo && !device.ssh_managed && (
          <div className="mf-card"><DeviceOperations device={device} session={session} /></div>
        )}

        <div className="mf-card">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-col gap-0.5">
              <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>删除设备</div>
              {!canDelete && (
                <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>需先断开连接或吊销凭证</div>
              )}
            </div>
            <MfButton
              variant="danger"
              size="sm"
              leftIcon={<Trash2 size={14} />}
              disabled={!canDelete || removeDevice.isPending}
              loading={removeDevice.isPending}
              onClick={() => setDeleteConfirmOpen(true)}
            >
              删除设备
            </MfButton>
          </div>
          {removeDevice.isError && (
            <MfAlert tone="danger" icon={<AlertCircle size={15} />} className="mt-3">
              {errorText(removeDevice.error)}
            </MfAlert>
          )}
        </div>
      </div>

      <MfModal
        opened={deleteConfirmOpen}
        onClose={() => setDeleteConfirmOpen(false)}
        title={`删除「${device.name}」`}
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
            将永久清除该设备的所有聊天记录、任务历史、探针数据与附件，无法恢复。
          </p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setDeleteConfirmOpen(false)}>取消</MfButton>
            <MfButton
              size="sm"
              variant="danger-solid"
              loading={removeDevice.isPending}
              onClick={() => {
                setDeleteConfirmOpen(false)
                removeDevice.mutate()
              }}
            >
              确认删除
            </MfButton>
          </div>
        </div>
      </MfModal>
    </div>
  )
}
