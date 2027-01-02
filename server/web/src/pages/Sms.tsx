import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  AlertCircle,
  Check,
  CheckCheck,
  Copy,
  Mail,
  MailOpen,
  RefreshCw,
  Search,
  X,
} from 'lucide-react'
import { errorText } from '../api'
import type { Device, Session } from '../api'
import { listDeviceSms, setDeviceSmsRead } from '../services/sms'
import type { SmsMessage } from '../services/sms'
import { MfAlert, MfBadge, MfButton, MfSegmented, MfSpinner } from '../ui/Primitives'
import { notifications } from '../ui/Toast'

const PAGE_SIZE = 50

const fullTimeFmt = new Intl.DateTimeFormat('zh-CN', {
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
})

const shortTimeFmt = new Intl.DateTimeFormat('zh-CN', {
  hour: '2-digit',
  minute: '2-digit',
  hour12: false,
})

const monthDayFmt = new Intl.DateTimeFormat('zh-CN', {
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  hour12: false,
})

function formatSmsTime(ts: number): string {
  if (!Number.isFinite(ts) || ts <= 0) return '—'
  const date = new Date(ts)
  const now = new Date()
  const sameYear = date.getFullYear() === now.getFullYear()
  const sameDay =
    sameYear && date.getMonth() === now.getMonth() && date.getDate() === now.getDate()
  if (sameDay) return `今天 ${shortTimeFmt.format(date)}`
  if (sameYear) return monthDayFmt.format(date)
  return fullTimeFmt.format(date)
}

function smsTypeLabel(msgType: number): string | null {
  switch (msgType) {
    case 2: return '已发送'
    case 3: return '草稿'
    case 4: return '发件箱'
    case 5: return '发送失败'
    case 6: return '待发送'
    default: return null
  }
}

/** Extract an apparent 4–8 digit verification code when OTP keywords are present. */
function extractVerificationCode(body: string): string | null {
  if (!/(验证码|校验码|动态码|确认码|安全码|登录码|口令|code|otp|passcode)/i.test(body)) {
    return null
  }
  const nearKeyword = body.match(
    /(?:验证码|校验码|动态码|确认码|安全码|登录码|口令|code|otp|passcode)[^0-9A-Za-z]{0,8}(\d{4,8})\b/i,
  )
  if (nearKeyword?.[1]) return nearKeyword[1]
  const beforeKeyword = body.match(
    /\b(\d{4,8})[^0-9]{0,10}(?:是您的|为您的|为本次)?(?:验证码|校验码|动态码|确认码|安全码|登录码)/i,
  )
  if (beforeKeyword?.[1]) return beforeKeyword[1]
  return null
}

async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch {
    // Fallback below.
  }
  try {
    const area = document.createElement('textarea')
    area.value = text
    area.style.position = 'fixed'
    area.style.opacity = '0'
    document.body.appendChild(area)
    area.select()
    const ok = document.execCommand('copy')
    document.body.removeChild(area)
    return ok
  } catch {
    return false
  }
}

export function SmsPage({ device, session }: { device: Device; session: Session }) {
  const [filterMode, setFilterMode] = useState<'all' | 'unread'>('all')
  const [searchInput, setSearchInput] = useState('')
  const [debouncedQuery, setDebouncedQuery] = useState('')
  const [messages, setMessages] = useState<SmsMessage[]>([])
  const [total, setTotal] = useState(0)
  const [unreadTotal, setUnreadTotal] = useState(0)
  const [hasMore, setHasMore] = useState(false)
  const [loading, setLoading] = useState(false)
  const [loadingMore, setLoadingMore] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [updatingIds, setUpdatingIds] = useState<Record<number, boolean>>({})
  const [markingAll, setMarkingAll] = useState(false)
  const [copiedKey, setCopiedKey] = useState<string | null>(null)

  const abortRef = useRef<AbortController | null>(null)
  const isAndroid = device.platform === 'android' && !device.is_demo && !device.revoked
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'

  useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedQuery(searchInput.trim()), 250)
    return () => window.clearTimeout(timer)
  }, [searchInput])

  const loadPage = useCallback(
    async (offset: number, append: boolean) => {
      if (!isAndroid || !online) return
      abortRef.current?.abort()
      const controller = new AbortController()
      abortRef.current = controller

      if (append) setLoadingMore(true)
      else setLoading(true)
      setError(null)

      try {
        const res = await listDeviceSms(
          device.id,
          session.csrf_token,
          {
            offset,
            limit: PAGE_SIZE,
            unreadOnly: filterMode === 'unread',
            query: debouncedQuery,
          },
          controller.signal,
        )
        if (controller.signal.aborted) return
        setTotal(res.total)
        setUnreadTotal(res.unread_total)
        setHasMore(res.has_more)
        setMessages(prev => {
          if (!append) return res.messages
          const seen = new Set(prev.map(m => m.id))
          const merged = [...prev]
          for (const item of res.messages) {
            if (!seen.has(item.id)) {
              seen.add(item.id)
              merged.push(item)
            }
          }
          return merged
        })
      } catch (err) {
        if (controller.signal.aborted) return
        setError(errorText(err))
      } finally {
        if (!controller.signal.aborted) {
          setLoading(false)
          setLoadingMore(false)
        }
      }
    },
    [device.id, session.csrf_token, filterMode, debouncedQuery, isAndroid, online],
  )

  useEffect(() => {
    void loadPage(0, false)
    return () => abortRef.current?.abort()
  }, [loadPage])

  const visibleUnreadIds = useMemo(
    () => messages.filter(m => !m.read).map(m => m.id).slice(0, 100),
    [messages],
  )

  async function handleToggleRead(msg: SmsMessage) {
    const nextRead = !msg.read
    setUpdatingIds(prev => ({ ...prev, [msg.id]: true }))
    try {
      const res = await setDeviceSmsRead(device.id, session.csrf_token, [msg.id], nextRead)
      const changedSet = new Set(res.ids.length > 0 ? res.ids : [msg.id])
      setMessages(prev => {
        const mapped = prev.map(item =>
          changedSet.has(item.id) ? { ...item, read: nextRead } : item,
        )
        return filterMode === 'unread' && nextRead
          ? mapped.filter(item => !item.read)
          : mapped
      })
      setUnreadTotal(prev => Math.max(0, prev + (nextRead ? -1 : 1)))
      if (filterMode === 'unread' && nextRead) {
        setTotal(prev => Math.max(0, prev - 1))
      }
    } catch (err) {
      notifications.show({ message: errorText(err), color: 'red' })
    } finally {
      setUpdatingIds(prev => {
        const next = { ...prev }
        delete next[msg.id]
        return next
      })
    }
  }

  async function handleMarkVisibleRead() {
    if (visibleUnreadIds.length === 0) return
    setMarkingAll(true)
    try {
      const res = await setDeviceSmsRead(device.id, session.csrf_token, visibleUnreadIds, true)
      const changedSet = new Set(res.ids)
      const count = changedSet.size
      if (count > 0) {
        setMessages(prev => {
          const mapped = prev.map(item =>
            changedSet.has(item.id) ? { ...item, read: true } : item,
          )
          return filterMode === 'unread' ? mapped.filter(item => !item.read) : mapped
        })
        setUnreadTotal(prev => Math.max(0, prev - count))
        if (filterMode === 'unread') {
          setTotal(prev => Math.max(0, prev - count))
        }
        notifications.show({ message: `已将 ${count} 条短信标为已读`, color: 'green' })
      }
    } catch (err) {
      notifications.show({ message: errorText(err), color: 'red' })
    } finally {
      setMarkingAll(false)
    }
  }

  async function handleCopy(key: string, value: string, label: string) {
    const ok = await copyText(value)
    if (ok) {
      setCopiedKey(key)
      notifications.show({ message: `已复制${label}`, color: 'green', autoClose: 1800 })
      window.setTimeout(() => {
        setCopiedKey(prev => (prev === key ? null : prev))
      }, 1500)
    } else {
      notifications.show({ message: '复制失败，请手动选中复制', color: 'red' })
    }
  }

  if (!isAndroid) {
    return (
      <div className="mx-auto max-w-[960px] px-4 sm:px-7 py-6">
        <MfAlert tone="warn" title="暂不支持短信查看">
          短信查看仅适用于已接入且未吊销的 Android 设备。
        </MfAlert>
      </div>
    )
  }

  return (
    <div className="mx-auto max-w-[960px] px-4 sm:px-7 py-5 sm:py-6 flex flex-col gap-4">
      <div className="flex items-center justify-between gap-3 flex-wrap">
        <div className="flex items-center gap-2.5 flex-wrap">
          <h2 className="m-0 text-[18px] font-bold tracking-[-0.2px]" style={{ color: 'var(--mf-ink)' }}>
            短信
          </h2>
          {unreadTotal > 0 ? (
            <MfBadge tone="info" size="sm" dot>
              {unreadTotal} 条未读
            </MfBadge>
          ) : (
            <MfBadge tone="muted" size="sm">暂无未读</MfBadge>
          )}
          <span className="text-[12px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>
            共 {total} 条
          </span>
        </div>

        <div className="flex items-center gap-2 flex-wrap">
          <MfButton
            size="sm"
            leftIcon={<CheckCheck size={14} />}
            loading={markingAll}
            disabled={!online || loading || visibleUnreadIds.length === 0}
            onClick={() => void handleMarkVisibleRead()}
          >
            本页标为已读{visibleUnreadIds.length > 0 ? ` (${visibleUnreadIds.length})` : ''}
          </MfButton>
          <MfButton
            size="sm"
            leftIcon={<RefreshCw size={14} className={loading ? 'mf-spin' : ''} />}
            disabled={!online || loading}
            onClick={() => void loadPage(0, false)}
          >
            刷新
          </MfButton>
        </div>
      </div>

      <div className="flex items-center justify-between gap-3 flex-wrap">
        <div className="relative flex-1 min-w-[220px] max-w-[420px]">
          <Search
            size={15}
            className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2"
            style={{ color: 'var(--mf-muted)' }}
          />
          <input
            type="search"
            className="mf-field-input pl-9 pr-8"
            placeholder="搜索号码或短信内容…"
            value={searchInput}
            onChange={e => setSearchInput(e.target.value)}
            disabled={!online}
          />
          {searchInput && (
            <button
              type="button"
              className="mf-icon-btn sm ghost absolute right-1 top-1/2 -translate-y-1/2"
              aria-label="清除搜索"
              onClick={() => setSearchInput('')}
            >
              <X size={14} />
            </button>
          )}
        </div>

        <MfSegmented
          value={filterMode}
          onChange={v => setFilterMode(v as 'all' | 'unread')}
          options={[
            { value: 'all', label: '全部短信' },
            { value: 'unread', label: unreadTotal > 0 ? `仅未读 (${unreadTotal})` : '仅未读' },
          ]}
        />
      </div>

      {!online && (
        <MfAlert tone="warn" title="设备当前离线">
          短信数据实时读取自 Android 设备且不在服务端保存，请等待设备重新上线后查看。
        </MfAlert>
      )}

      {error && (
        <MfAlert tone="danger" icon={<AlertCircle size={15} />}>
          <div className="flex items-center justify-between gap-3 flex-wrap">
            <span>{error}</span>
            {online && (
              <MfButton size="xs" onClick={() => void loadPage(0, false)}>
                重试
              </MfButton>
            )}
          </div>
        </MfAlert>
      )}

      {online && loading && messages.length === 0 && (
        <div className="mf-card flex items-center justify-center gap-2.5 py-14 text-[13px]" style={{ color: 'var(--mf-muted)' }}>
          <MfSpinner size={18} />
          <span>正在从设备读取短信…</span>
        </div>
      )}

      {online && !loading && !error && messages.length === 0 && (
        <div className="mf-card flex flex-col items-center justify-center gap-2 py-14 text-center">
          <Mail size={26} style={{ color: 'var(--mf-muted)', opacity: 0.6 }} />
          <div className="text-[14px] font-medium" style={{ color: 'var(--mf-ink)' }}>
            {debouncedQuery
              ? '没有匹配的短信'
              : filterMode === 'unread'
                ? '没有未读短信'
                : '设备上暂无短信记录'}
          </div>
          {(debouncedQuery || filterMode === 'unread') && (
            <MfButton
              size="xs"
              variant="ghost"
              onClick={() => {
                setSearchInput('')
                setFilterMode('all')
              }}
            >
              查看全部短信
            </MfButton>
          )}
        </div>
      )}

      {messages.length > 0 && (
        <div className="flex flex-col gap-2.5">
          {messages.map(msg => {
            const busy = Boolean(updatingIds[msg.id])
            const typeTag = smsTypeLabel(msg.msg_type)
            const code = extractVerificationCode(msg.body)
            const codeCopyKey = `code-${msg.id}`
            const bodyCopyKey = `body-${msg.id}`

            return (
              <div
                key={msg.id}
                className="mf-card flex flex-col gap-2 transition-colors"
                style={{
                  borderColor: msg.read ? 'var(--mf-border)' : 'var(--mf-accent)',
                  background: msg.read ? 'var(--mf-card)' : 'var(--mf-card-subtle)',
                }}
              >
                <div className="flex items-center justify-between gap-2 flex-wrap">
                  <div className="flex items-center gap-2 min-w-0 flex-wrap">
                    <span
                      className="inline-block w-2 h-2 rounded-full flex-none"
                      style={{
                        background: msg.read ? 'transparent' : 'var(--mf-accent)',
                        border: msg.read ? '1px solid var(--mf-border-strong)' : 'none',
                      }}
                      title={msg.read ? '已读' : '未读'}
                    />
                    <span
                      className={`text-[14px] truncate ${msg.read ? 'font-medium' : 'font-semibold'}`}
                      style={{ color: 'var(--mf-ink)' }}
                    >
                      {msg.address || '未知号码'}
                    </span>
                    {!msg.read && <MfBadge tone="info" size="sm">未读</MfBadge>}
                    {typeTag && <MfBadge tone="muted" size="sm">{typeTag}</MfBadge>}
                    {msg.sub_id !== null && msg.sub_id !== undefined && msg.sub_id > 0 && (
                      <MfBadge tone="muted" size="sm">SIM {msg.sub_id}</MfBadge>
                    )}
                  </div>

                  <div className="flex items-center gap-1.5 flex-none">
                    <span
                      className="text-[11.5px] tabular-nums mr-1"
                      style={{ color: 'var(--mf-muted)' }}
                      title={msg.date > 0 ? fullTimeFmt.format(new Date(msg.date)) : ''}
                    >
                      {formatSmsTime(msg.date)}
                    </span>

                    {code && (
                      <MfButton
                        size="xs"
                        variant="accent"
                        leftIcon={copiedKey === codeCopyKey ? <Check size={12} /> : <Copy size={12} />}
                        onClick={() => void handleCopy(codeCopyKey, code, `验证码 ${code}`)}
                      >
                        验证码 {code}
                      </MfButton>
                    )}

                    <button
                      type="button"
                      className="mf-icon-btn sm"
                      title="复制短信全文"
                      aria-label="复制短信全文"
                      onClick={() => void handleCopy(bodyCopyKey, msg.body, '短信全文')}
                    >
                      {copiedKey === bodyCopyKey ? <Check size={13} /> : <Copy size={13} />}
                    </button>

                    <MfButton
                      size="xs"
                      variant={msg.read ? 'ghost' : 'default'}
                      loading={busy}
                      leftIcon={msg.read ? <Mail size={12} /> : <MailOpen size={12} />}
                      onClick={() => void handleToggleRead(msg)}
                    >
                      {msg.read ? '标为未读' : '标为已读'}
                    </MfButton>
                  </div>
                </div>

                <div
                  className="text-[13.5px] leading-relaxed whitespace-pre-wrap break-words select-text pl-4"
                  style={{ color: msg.read ? 'var(--mf-muted)' : 'var(--mf-ink)' }}
                >
                  {msg.body || '（空内容）'}
                </div>
              </div>
            )
          })}

          <div className="flex items-center justify-between gap-2 pt-1 text-[12px]" style={{ color: 'var(--mf-muted)' }}>
            <span className="tabular-nums">
              已显示 {messages.length} / {total} 条
            </span>
            {hasMore && (
              <MfButton
                size="sm"
                loading={loadingMore}
                disabled={!online || loading}
                onClick={() => void loadPage(messages.length, true)}
              >
                加载更多
              </MfButton>
            )}
          </div>
        </div>
      )}
    </div>
  )
}
