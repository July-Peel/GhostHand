import { useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertCircle, ChevronDown } from 'lucide-react'
import { agentAPI, rdpKey } from './agent-api'
import type { RDPAction, RDPStatus } from './agent-api'
import { devicesKey, errorText } from './api'
import type { Device, Session } from './api'
import { desktops } from './device-ui'
import { MfAlert, MfBadge, MfButton, MfInput, MfModal, MfPasswordInput } from './ui/Primitives'
import { notifications } from './ui/Toast'

const rdpErrors: Record<string, string> = {
  E_RDP_NOT_SUPPORTED: '当前 Windows 版本不支持远程桌面服务端。',
  E_RDP_DISABLED: '请启用 Windows 远程桌面并确认 TermService 正在运行。',
  E_RDP_PORT_CLOSED: '本机回环端口无法连接，请核对 RDP 端口。',
  E_RDP_NOT_SERVICE_MODE: '请以 Windows SYSTEM 服务方式运行 Core。',
  E_RDP_USER_MISMATCH: '配置账号与控制台用户不一致。',
  E_RDP_AUTH_FAILED: 'Windows 账号或密码错误。',
  E_RDP_BLANK_PASSWORD_RESTRICTED: '系统策略不允许空密码远程登录。',
  E_RDP_ACCOUNT_LOCKED: 'Windows 账号已锁定或密码过期。',
  E_RDP_ACCESS_DENIED: 'Windows 拒绝远程桌面访问。',
  E_RDP_TSCON_FAILED: '未能将远程会话交还物理控制台。',
  E_RDP_TICKET_EXPIRED: '解锁票据已过期，请重试。',
  E_RDP_TIMEOUT: '解锁或执行器就绪超时。',
  E_RDP_CLIENT_UNAVAILABLE: '未找到 FreeRDP 客户端。',
  E_RDP_CERTIFICATE: '无法验证本机 RDP 证书。',
  E_RDP_FIREWALL: '检测到入站 RDP 规则或防火墙异常。',
  E_RDP_CONNECTION: '远程桌面连接失败。',
  E_HELPER_UNAVAILABLE: 'Windows 执行器不可用。',
  E_BUSY: '设备正在执行其他桌面操作。',
}

const resultText = (code?: string) => rdpErrors[code ?? ''] ?? '远程桌面操作失败。'

const stages: Record<string, string> = {
  preflight: '检测本机环境…',
  login: '正在登录 Windows…',
  transfer: '交还物理屏…',
  helper: '等待执行器就绪…',
}

export function RDPSection({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const queryKey = rdpKey(device.id)
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  const [unlockConfirmOpen, setUnlockConfirmOpen] = useState(false)
  const [openPanel, setOpenPanel] = useState<'preflight' | 'credentials' | null>(null)

  const status = useQuery({
    queryKey,
    queryFn: ({ signal }) => agentAPI.rdpStatus(device.id, signal),
    retry: false,
  })
  const action = useMutation({
    mutationFn: ({ kind, confirmed = false }: { kind: RDPAction; confirmed?: boolean }) =>
      agentAPI.rdpOperate(device.id, kind, confirmed, session.csrf_token),
    onSuccess: res => {
      if (res.ok && res.kind !== 'rdp.preflight') {
        notifications.show({ message: res.kind === 'rdp.lock' ? '桌面已锁定' : '桌面已解锁', color: 'teal' })
      }
    },
    onSettled: () => {
      void client.invalidateQueries({ queryKey: devicesKey })
      return client.invalidateQueries({ queryKey })
    },
  })

  const data = status.data
  const preflight = data?.preflight?.detail
  const busy = action.isPending || !!data?.operation
  const unlocking = data?.operation === 'rdp.unlock' || (action.isPending && action.variables.kind === 'unlock')

  function handleUnlockClick() {
    if (data?.suspended) {
      setUnlockConfirmOpen(true)
    } else {
      action.mutate({ kind: 'unlock' })
    }
  }

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>远程解锁 (RDP)</span>
          <MfBadge size="sm" tone="muted">{desktops[device.desktop_state]}</MfBadge>
          {data?.preflight && (
            <MfBadge size="sm" dot tone={data.preflight.ok ? 'ok' : 'warn'}>
              {data.preflight.ok ? '环境正常' : '需调整'}
            </MfBadge>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <MfButton
            size="sm"
            loading={unlocking}
            disabled={!online || !data?.configured || busy}
            onClick={handleUnlockClick}
          >
            解锁桌面
          </MfButton>
          {device.desktop_state === 'unlocked' && (
            <MfButton
              size="sm"
              loading={action.isPending && action.variables.kind === 'lock'}
              disabled={!online || busy}
              onClick={() => action.mutate({ kind: 'lock' })}
            >
              锁屏
            </MfButton>
          )}
          <MfButton
            size="sm"
            variant="ghost"
            loading={action.isPending && action.variables.kind === 'preflight'}
            disabled={!online || !data || busy}
            onClick={() => action.mutate({ kind: 'preflight' })}
          >
            环境检测
          </MfButton>
        </div>
      </div>

      {unlocking && (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
          {stages[data?.stage ?? 'preflight'] ?? stages.preflight}
        </div>
      )}
      {data?.suspended && (
        <MfAlert tone="danger" icon={<AlertCircle size={15} />}>
          自动解锁已暂停，凭据连续被拒，请更新密码。
        </MfAlert>
      )}
      {preflight && preflight.firewall_rdp_inbound_open !== false && (
        <MfAlert tone="warn">
          {preflight.firewall_rdp_inbound_open
            ? '检测到 RDP 端口可能允许外部入站，建议限制为本机回环。'
            : '无法确认 RDP 防火墙入站规则。'}
        </MfAlert>
      )}
      {data?.blank_password && preflight?.blank_password_restricted && (
        <MfAlert tone="warn">
          Windows 安全策略限制空密码远程登录，请设置密码后更新凭据。
        </MfAlert>
      )}
      {!!data?.last_unlock_at && (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
          最近解锁：{new Date(data.last_unlock_at).toLocaleString('zh-CN')} · {data.last_result === 'ok' ? '成功' : resultText(data.last_result)}
        </div>
      )}
      {action.isError && <MfAlert tone="danger">{errorText(action.error)}</MfAlert>}
      {action.isSuccess && !action.data.ok && <MfAlert tone="danger">{resultText(action.data.code)}</MfAlert>}
      {status.isError && (
        <MfAlert tone="danger">
          <div className="flex items-center justify-between gap-2">
            <span className="text-[12.5px]">{errorText(status.error)}</span>
            <MfButton size="xs" variant="ghost" onClick={() => void status.refetch()}>重试</MfButton>
          </div>
        </MfAlert>
      )}

      {(preflight || data) && (
        <div className="flex flex-col gap-2">
          {preflight && (
            <div
              className="overflow-hidden rounded-[12px] border"
              style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
            >
              <button
                type="button"
                className="flex w-full cursor-pointer items-center justify-between border-0 bg-transparent px-3.5 py-2.5 text-left text-[12.5px] font-medium"
                style={{ color: 'var(--mf-ink)' }}
                aria-expanded={openPanel === 'preflight'}
                onClick={() => setOpenPanel(cur => cur === 'preflight' ? null : 'preflight')}
              >
                <span>环境检测报告</span>
                <ChevronDown
                  size={15}
                  style={{
                    color: 'var(--mf-muted)',
                    transform: openPanel === 'preflight' ? 'rotate(180deg)' : undefined,
                    transition: 'transform 0.16s ease',
                  }}
                />
              </button>
              {openPanel === 'preflight' && (
                <div className="border-t px-3.5 py-3" style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}>
                  <RDPPreflightReport preflight={preflight} />
                </div>
              )}
            </div>
          )}
          {data && (
            <div
              className="overflow-hidden rounded-[12px] border"
              style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
            >
              <button
                type="button"
                className="flex w-full cursor-pointer items-center justify-between border-0 bg-transparent px-3.5 py-2.5 text-left text-[12.5px] font-medium"
                style={{ color: 'var(--mf-ink)' }}
                aria-expanded={openPanel === 'credentials'}
                onClick={() => setOpenPanel(cur => cur === 'credentials' ? null : 'credentials')}
              >
                <span>解锁凭据与策略</span>
                <ChevronDown
                  size={15}
                  style={{
                    color: 'var(--mf-muted)',
                    transform: openPanel === 'credentials' ? 'rotate(180deg)' : undefined,
                    transition: 'transform 0.16s ease',
                  }}
                />
              </button>
              {openPanel === 'credentials' && (
                <div className="border-t px-3.5 py-3" style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}>
                  <RDPCredentials key={device.id} device={device.id} csrf={session.csrf_token} data={data} busy={busy} />
                </div>
              )}
            </div>
          )}
        </div>
      )}

      <MfModal
        opened={unlockConfirmOpen}
        onClose={() => setUnlockConfirmOpen(false)}
        title="确认手动解锁"
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
            自动解锁已暂停，是否仍使用当前凭据尝试一次解锁？
          </p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setUnlockConfirmOpen(false)}>取消</MfButton>
            <MfButton
              size="sm"
              variant="primary"
              onClick={() => {
                setUnlockConfirmOpen(false)
                action.mutate({ kind: 'unlock', confirmed: true })
              }}
            >
              确认解锁
            </MfButton>
          </div>
        </div>
      </MfModal>
    </div>
  )
}

function RDPPreflightReport({ preflight: p }: { preflight: NonNullable<NonNullable<RDPStatus['preflight']>['detail']> }) {
  const time = (minutes: number | null) => minutes === null ? '未知' : minutes === 0 ? '从不' : `${minutes} 分钟`
  const rows: [string, string][] = [
    ['Windows', `${p.os_version} ${p.edition} · ${p.rdp_supported ? '支持' : '不支持'}`],
    ['远程桌面', `${p.rdp_enabled ? '已启用' : '未启用'} · ${p.termservice_running ? '运行中' : '未运行'}`],
    ['回环端口', p.port_reachable ? '可连接' : '无法连接'],
    ['NLA', p.nla_required ? '要求' : '未强制'],
    ['监听器证书', p.certificate_available ? '可用' : '未找到'],
    ['Core', p.service_mode ? 'SYSTEM 服务' : '非服务模式'],
    ['RDP 客户端', p.client_available ? 'FreeRDP 就绪' : '未找到'],
    ['控制台', p.console_session.state === 'none' ? '未登录' : p.console_session.state === 'unknown' ? '未知' : `${p.console_session.username} · ${desktops[p.console_session.state]}`],
    ['睡眠超时', `电源 ${time(p.sleep_ac_minutes)} · 电池 ${time(p.sleep_dc_minutes)}`],
    ['入站防火墙', p.firewall_rdp_inbound_open === null ? '无法确认' : p.firewall_rdp_inbound_open ? '允许外部入站' : '仅回环'],
  ]

  return (
    <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
      {rows.map(([k, v]) => (
        <div key={k} className="flex items-baseline gap-2 min-w-0">
          <span className="w-[82px] flex-none text-[12px]" style={{ color: 'var(--mf-muted)' }}>{k}</span>
          <span className="text-[12.5px] break-words" style={{ color: 'var(--mf-ink)' }}>{v}</span>
        </div>
      ))}
    </div>
  )
}

function RDPCredentials({ device, csrf, data, busy }: { device: string; csrf: string; data: RDPStatus; busy: boolean }) {
  const client = useQueryClient()
  const form = useRef<HTMLFormElement>(null)
  const [blankEdit, setBlankEdit] = useState<{ version: string; checked: boolean } | null>(null)
  const [passwordEdit, setPasswordEdit] = useState<{ version: string; value: string } | null>(null)
  const [port, setPort] = useState<string>(String(data.rdp_port))
  const [clearConfirmOpen, setClearConfirmOpen] = useState(false)

  const version = JSON.stringify([
    data.configured, data.username, data.domain, data.blank_password, data.rdp_port,
    data.auto_unlock, data.auto_relock, data.keep_system_awake,
  ])
  const blankPassword = blankEdit?.version === version ? blankEdit.checked : data.blank_password
  const passwordValue = passwordEdit?.version === version ? passwordEdit.value : ''
  const passwordHint = !data.configured ? '无密码可留空' : data.blank_password ? '当前为无密码账号' : '留空保留原密码'

  const save = useMutation({
    mutationFn: (remove: boolean) => {
      if (remove) return agentAPI.rdpConfig(device, { clear: true }, csrf)
      const fields = new FormData(form.current!)
      const explicitBlank = fields.has('blank_password')
      const secret = explicitBlank ? '' : passwordValue
      setPasswordEdit(null)
      return agentAPI.rdpConfig(device, {
        username: String(fields.get('username') ?? ''),
        domain: String(fields.get('domain') ?? ''),
        rdp_port: Number(port) || 3389,
        password: secret,
        blank_password: explicitBlank || (!data.configured && secret === ''),
        auto_unlock: fields.has('auto_unlock'),
        auto_relock: fields.has('auto_relock'),
        keep_system_awake: fields.has('keep_system_awake'),
      }, csrf)
    },
    onSuccess: (_, removed) => {
      setBlankEdit(null)
      setPasswordEdit(null)
      notifications.show({ message: removed ? '已清除解锁凭据' : '已保存解锁配置', color: 'teal' })
      return client.invalidateQueries({ queryKey: rdpKey(device) })
    },
  })

  return (
    <>
      <form key={version} ref={form} onSubmit={e => { e.preventDefault(); save.mutate(false) }}>
        <div className="flex flex-col gap-3">
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <MfInput
              label="Windows 用户名"
              name="username"
              required
              maxLength={200}
              defaultValue={data.username}
              autoComplete="off"
            />
            <MfInput
              label="域 / 计算机名"
              name="domain"
              maxLength={200}
              defaultValue={data.domain}
              placeholder="选填"
              autoComplete="off"
            />
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <MfPasswordInput
              label="Windows 密码"
              autoComplete="new-password"
              disabled={blankPassword}
              placeholder={blankPassword ? '无密码' : passwordHint}
              value={passwordValue}
              onChange={e => setPasswordEdit({ version, value: e.currentTarget.value })}
            />
            <MfInput
              type="number"
              label="RDP 端口"
              min={1}
              max={65535}
              value={port}
              onChange={e => setPort(e.currentTarget.value)}
              required
            />
          </div>
          <div className="flex flex-col gap-2 pt-0.5">
            <label className="inline-flex items-center gap-2 text-[12.5px] cursor-pointer" style={{ color: 'var(--mf-ink)' }}>
              <input
                type="checkbox"
                name="blank_password"
                checked={blankPassword}
                style={{ accentColor: 'var(--mf-accent)' }}
                onChange={e => {
                  const checked = e.currentTarget.checked
                  if (checked) setPasswordEdit(null)
                  setBlankEdit({ version, checked })
                }}
              />
              <span>无密码账号</span>
            </label>
            <label className="inline-flex items-center gap-2 text-[12.5px] cursor-pointer" style={{ color: 'var(--mf-ink)' }}>
              <input
                type="checkbox"
                name="auto_unlock"
                defaultChecked={data.auto_unlock}
                style={{ accentColor: 'var(--mf-accent)' }}
              />
              <span>遇到锁屏时自动解锁</span>
            </label>
            <label className="inline-flex items-center gap-2 text-[12.5px] cursor-pointer" style={{ color: 'var(--mf-ink)' }}>
              <input
                type="checkbox"
                name="auto_relock"
                defaultChecked={data.auto_relock}
                style={{ accentColor: 'var(--mf-accent)' }}
              />
              <span>任务结束后自动锁屏</span>
            </label>
            <label className="inline-flex items-center gap-2 text-[12.5px] cursor-pointer" style={{ color: 'var(--mf-ink)' }}>
              <input
                type="checkbox"
                name="keep_system_awake"
                defaultChecked={data.keep_system_awake}
                style={{ accentColor: 'var(--mf-accent)' }}
              />
              <span>保持系统不睡眠</span>
            </label>
          </div>

          {save.isError && <MfAlert tone="danger">{errorText(save.error)}</MfAlert>}

          <div className="flex justify-end gap-2">
            {data.configured && (
              <MfButton
                size="sm"
                variant="danger"
                disabled={busy || save.isPending}
                onClick={() => setClearConfirmOpen(true)}
              >
                清除凭据
              </MfButton>
            )}
            <MfButton size="sm" variant="primary" type="submit" loading={save.isPending} disabled={busy}>
              保存配置
            </MfButton>
          </div>
        </div>
      </form>

      <MfModal
        opened={clearConfirmOpen}
        onClose={() => setClearConfirmOpen(false)}
        title="清除解锁凭据"
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
            确定清除该设备保存的 Windows 解锁凭据？
          </p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setClearConfirmOpen(false)}>取消</MfButton>
            <MfButton
              size="sm"
              variant="danger-solid"
              loading={save.isPending}
              onClick={() => {
                setClearConfirmOpen(false)
                save.mutate(true)
              }}
            >
              确认清除
            </MfButton>
          </div>
        </div>
      </MfModal>
    </>
  )
}
