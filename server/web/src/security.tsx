import { useEffect, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { RefreshCw, Sparkles } from 'lucide-react'
import { api, errorText } from './api'
import { MfAlert, MfButton, MfModal, MfPasswordInput, MfSpinner } from './ui/Primitives'

const passwordHint = '12–128 位，包含大小写英文字母、数字和英文特殊符号。'

function strong(value: string) {
  const size = Array.from(value).length
  return size >= 12 && size <= 128 && /[A-Z]/.test(value) && /[a-z]/.test(value)
    && /[0-9]/.test(value) && /[\x21-\x2f\x3a-\x40\x5b-\x60\x7b-\x7e]/.test(value)
    && !/\p{Cc}/u.test(value)
}

export function validateNewPassword(value: string, confirm: string) {
  if (!strong(value)) return passwordHint
  return value === confirm ? '' : '两次输入的新密码不一致。'
}

function generatePassword() {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@'
  for (;;) {
    const bytes = crypto.getRandomValues(new Uint8Array(24))
    const value = Array.from(bytes, b => alphabet[b & 63]).join('')
    if (strong(value)) return value
  }
}

export function NewPasswordFields({ password, confirm, onPassword, onConfirm, disabled }: {
  password: string; confirm: string; onPassword: (v: string) => void; onConfirm: (v: string) => void; disabled: boolean
}) {
  const [generated, setGenerated] = useState(false)
  return (
    <div className="flex flex-col gap-3">
      <MfPasswordInput
        label="新密码"
        description={passwordHint}
        autoComplete="new-password"
        minLength={12}
        required
        disabled={disabled}
        value={password}
        onChange={e => { setGenerated(false); onPassword(e.currentTarget.value) }}
      />
      <MfPasswordInput
        label="确认新密码"
        autoComplete="new-password"
        minLength={12}
        required
        disabled={disabled}
        value={confirm}
        onChange={e => onConfirm(e.currentTarget.value)}
      />
      <div className="flex items-center gap-2.5 flex-wrap">
        <MfButton
          size="sm"
          leftIcon={<Sparkles size={13} />}
          disabled={disabled}
          onClick={() => {
            const value = generatePassword()
            onPassword(value)
            onConfirm(value)
            setGenerated(true)
          }}
        >
          生成随机密码
        </MfButton>
        {generated && (
          <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
            请先查看并保存新密码。
          </span>
        )}
      </div>
    </div>
  )
}

export function SessionSecurity({ csrf }: { csrf: string }) {
  const [opened, setOpened] = useState(false)
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const reply = useRef<((ok: boolean) => void) | null>(null)

  useEffect(() => {
    function verify(event: Event) {
      event.preventDefault()
      reply.current = (event as CustomEvent<(ok: boolean) => void>).detail
      setOpened(true)
    }
    window.addEventListener('ghosthand:verify', verify)
    return () => {
      window.removeEventListener('ghosthand:verify', verify)
      reply.current?.(false)
      reply.current = null
    }
  }, [])

  useEffect(() => {
    let last = 0
    let timer: number | undefined
    function send() {
      timer = undefined
      last = Date.now()
      void api.activity(csrf).catch(() => {})
    }
    function activity(event: Event) {
      if (!event.isTrusted || timer !== undefined) return
      const wait = last + 20_000 - Date.now()
      if (wait <= 0) send()
      else timer = window.setTimeout(send, wait)
    }
    const events = ['keydown', 'pointerdown', 'wheel', 'input', 'touchstart']
    for (const name of events) window.addEventListener(name, activity, { passive: true, capture: true })
    const controller = new AbortController()
    const check = () => {
      void api.session(controller.signal).then(result => {
        if (!controller.signal.aborted && result?.csrf_token !== csrf) {
          window.dispatchEvent(new Event('ghosthand:unauthorized'))
        }
      }).catch(() => {})
    }
    const poll = window.setInterval(check, 30_000)
    document.addEventListener('visibilitychange', check)
    return () => {
      controller.abort()
      window.clearTimeout(timer)
      window.clearInterval(poll)
      document.removeEventListener('visibilitychange', check)
      for (const name of events) window.removeEventListener(name, activity, true)
    }
  }, [csrf])

  function finish(ok: boolean) {
    reply.current?.(ok)
    reply.current = null
    setPassword('')
    setError('')
    setOpened(false)
  }

  return (
    <MfModal title="确认访问密码" opened={opened} onClose={() => !busy && finish(false)} size="sm">
      <form
        className="flex flex-col gap-3.5"
        onSubmit={async e => {
          e.preventDefault()
          if (!password || busy) return
          setBusy(true)
          try {
            await api.verify(password, csrf)
            finish(true)
          } catch (problem) {
            setError(errorText(problem))
          } finally {
            setBusy(false)
          }
        }}
      >
        <p className="m-0 text-[13px]" style={{ color: 'var(--mf-muted)' }}>
          此操作需要验证管理员身份。验证后 5 分钟内无需重复输入。
        </p>
        <MfPasswordInput
          label="访问密码"
          autoFocus
          autoComplete="current-password"
          required
          disabled={busy}
          value={password}
          onChange={e => setPassword(e.currentTarget.value)}
          error={error}
        />
        <div className="flex items-center justify-end gap-2 pt-1">
          <MfButton disabled={busy} onClick={() => finish(false)}>取消</MfButton>
          <MfButton type="submit" variant="primary" loading={busy}>验证并继续</MfButton>
        </div>
      </form>
    </MfModal>
  )
}

const labels: Record<string, string> = {
  'auth.login': '登录成功', 'auth.logout': '退出登录', 'auth.expired': '会话到期',
  'auth.failed': '密码验证失败', 'auth.throttled': '密码验证失败，已限流',
  'auth.password_change': '修改密码', 'auth.reauthenticated': '再次验证成功',
  'security.access': '敏感操作请求', 'mcp.token_issue': '生成 MCP 令牌',
  'mcp.token_revoke': '撤销 MCP 令牌', 'ssh.disconnect': '断开 SSH',
}

export function SecurityEvents() {
  const events = useQuery({ queryKey: ['security-events'], queryFn: ({ signal }) => api.securityEvents(signal), gcTime: 0 })
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>安全日志 · 最近 100 条</span>
        <MfButton size="sm" variant="ghost" leftIcon={<RefreshCw size={13} />} loading={events.isFetching} onClick={() => void events.refetch()}>
          刷新
        </MfButton>
      </div>
      {events.isPending && <MfSpinner size={16} />}
      {events.isError && <MfAlert tone="danger">{errorText(events.error)}</MfAlert>}
      <div className="overflow-x-auto max-h-[380px] overflow-y-auto rounded-[12px] border" style={{ borderColor: 'var(--mf-border)' }}>
        <table className="mf-table">
          <thead>
            <tr>
              <th>时间</th>
              <th>事件</th>
              <th>来源</th>
            </tr>
          </thead>
          <tbody>
            {events.data?.map((row, i) => {
              const isDanger = ['auth.failed', 'auth.throttled'].includes(row.action)
              return (
                <tr key={i}>
                  <td className="whitespace-nowrap text-[12px]" style={{ color: 'var(--mf-muted)' }}>
                    {new Date(row.time).toLocaleString()}
                  </td>
                  <td>
                    <div className="font-medium text-[13px]" style={{ color: isDanger ? 'var(--mf-danger-fg)' : 'var(--mf-ink)' }}>
                      {labels[row.action] ?? row.action}
                    </div>
                    {row.route && <div className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>{row.route}</div>}
                  </td>
                  <td className="max-w-[240px]">
                    <div className="text-[12px] font-medium">{row.ip || '—'}</div>
                    {row.ua && (
                      <div className="text-[11px] truncate" style={{ color: 'var(--mf-muted)' }} title={row.ua}>
                        {row.ua}
                      </div>
                    )}
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </div>
  )
}
