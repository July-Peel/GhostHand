import { useEffect, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Alert, Button, Group, Loader, Modal, PasswordInput, Stack, Table, Text } from '@mantine/core'
import { api, errorText } from './api'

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
  // 64 characters, so each six-bit index is equally likely.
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
  return <>
    <PasswordInput label="新密码" description={passwordHint} autoComplete="new-password" minLength={12}
      required disabled={disabled} value={password}
      onChange={e => { setGenerated(false); onPassword(e.currentTarget.value) }} />
    <PasswordInput label="确认新密码" autoComplete="new-password" minLength={12}
      required disabled={disabled} value={confirm} onChange={e => onConfirm(e.currentTarget.value)} />
    <Group gap="xs">
      <Button type="button" size="compact-sm" variant="light" disabled={disabled} onClick={() => {
        const value = generatePassword()
        onPassword(value)
        onConfirm(value)
        setGenerated(true)
      }}>生成随机密码</Button>
      {generated && <Text size="xs" c="dimmed">请先查看并保存新密码。</Text>}
    </Group>
  </>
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
    // Background requests never extend a session. Coalesce real input, including a trailing event.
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

  return <Modal title="确认访问密码" opened={opened} onClose={() => !busy && finish(false)} centered size="sm">
    <form onSubmit={async e => {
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
    }}>
      <Stack gap="sm">
        <Text size="sm" c="dimmed">此操作需要验证身份。验证后 5 分钟内无需重复输入。</Text>
        <PasswordInput label="访问密码" data-autofocus autoComplete="current-password" required
          disabled={busy} value={password} onChange={e => setPassword(e.currentTarget.value)} error={error} />
        <Group justify="flex-end">
          <Button type="button" variant="default" disabled={busy} onClick={() => finish(false)}>取消</Button>
          <Button type="submit" loading={busy}>验证并继续</Button>
        </Group>
      </Stack>
    </form>
  </Modal>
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
  return <Stack gap="sm">
    <Group justify="space-between">
      <Text fw={600} size="sm">安全日志 · 最近 100 条</Text>
      <Button size="compact-sm" variant="subtle" loading={events.isFetching} onClick={() => void events.refetch()}>刷新</Button>
    </Group>
    {events.isPending && <Loader size="xs" />}
    {events.isError && <Alert color="red">{errorText(events.error)}</Alert>}
    <Table.ScrollContainer minWidth={560} maxHeight={390}>
      <Table stickyHeader verticalSpacing="xs">
        <Table.Thead><Table.Tr><Table.Th>时间</Table.Th><Table.Th>事件</Table.Th><Table.Th>来源</Table.Th></Table.Tr></Table.Thead>
        <Table.Tbody>{events.data?.map((row, i) => <Table.Tr key={i}>
          <Table.Td><Text size="xs">{new Date(row.time).toLocaleString()}</Text></Table.Td>
          <Table.Td>
            <Text size="sm" c={['auth.failed', 'auth.throttled'].includes(row.action) ? 'red' : undefined}>
              {labels[row.action] ?? row.action}
            </Text>
            {row.route && <Text size="xs" c="dimmed">{row.route}</Text>}
          </Table.Td>
          <Table.Td maw={230}>
            <Text size="xs">{row.ip || '—'}</Text>
            {row.ua && <Text size="xs" lineClamp={2} c="dimmed" title={row.ua}>{row.ua}</Text>}
          </Table.Td>
        </Table.Tr>)}</Table.Tbody>
      </Table>
    </Table.ScrollContainer>
  </Stack>
}
