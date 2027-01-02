import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import type { ClipboardEvent, DragEvent, FormEvent, KeyboardEvent, ReactNode } from 'react'
import { useInfiniteQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import {
  ArrowUp,
  BatteryCharging,
  Camera,
  Check,
  ChevronDown,
  CircleAlert,
  Copy,
  Download,
  Info,
  Plug,
  PlugZap,
  Plus,
  Send,
  Shield,
  Terminal,
  Trash2,
  X,
  Zap,
} from 'lucide-react'
import { api, devicesKey, errorText, FREE_CHAT_ID, messagesKey } from './api'
import type { Command, ConfirmCard, Device, MediaCard, Message, Session, StatusCard, TaskAction, TaskCard } from './api'
import { Battery, Connection, DeviceIcon, desktops, helpers } from './device-ui'
import { detectMentionQuery, deviceMentionTokens, renderDeviceMentions } from './device-mentions'
import { SSHFeedback, useSSHConnection } from './agent-ui'
import { MarkdownContent } from './markdown'
import { acceptedChatImages, maxChatImages, prepareChatImage } from './chat-images'
import type { PendingImage } from './chat-images'
import type { TerminalShell } from './terminal-modal'
import { useDraftsStore } from './state/drafts'
import type { DraftAttachment } from './state/drafts'
import { MfAlert, MfBadge, MfButton, MfModal, MfProgress, MfSpinner } from './ui/Primitives'
import { notifications } from './ui/Toast'

const timeFormat = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })

const stateText: Record<TaskCard['state'], string> = {
  queued: '排队中',
  dispatched: '待接收',
  running: '执行中',
  paused: '已暂停',
  waiting_user: '等待确认',
  cancelling: '终止中',
  succeeded: '已完成',
  cancelled: '已取消',
  expired: '已过期',
  failed: '失败',
  unknown: '待核实',
}

const stepText: Record<string, string> = {
  running: '进行中',
  waiting_user: '待确认',
  succeeded: '完成',
  failed: '失败',
  cancelled: '已取消',
  expired: '已过期',
  queued: '排队中',
  returning: '回传中',
  unknown: '待核实',
}

const pendingToolStates = new Set(['queued', 'running', 'returning'])

const taskErrors: Record<string, string> = {
  E_DESKTOP_LOCKED: '请登录或解锁 Windows 桌面后重试。',
  E_HELPER_UNAVAILABLE: 'Windows 执行器暂时不可用。',
  E_UPLOAD: '截图上传失败。',
  E_CAP_UNSUPPORTED: '设备不支持此项任务。',
  E_BUSY: '设备正在处理其他截图。',
  E_TIMEOUT: '等待设备操作超时。',
  E_INTERNAL: '任务执行错误。',
}

const commandIcons = { 'device.battery': Zap, 'device.info': Info, 'screen.capture': Camera }
type PendingAttachment = DraftAttachment

function InlineCopyButton({ value, ariaLabel }: { value: string; ariaLabel: string }) {
  const [copied, setCopied] = useState(false)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => () => window.clearTimeout(timer.current), [])

  async function doCopy() {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      window.clearTimeout(timer.current)
      timer.current = window.setTimeout(() => setCopied(false), 1500)
    } catch { /* ignore */ }
  }

  return (
    <button
      type="button"
      className="mf-icon-btn sm ghost"
      title={copied ? '已复制' : '复制'}
      aria-label={ariaLabel}
      onClick={() => void doCopy()}
      style={copied ? { color: 'var(--mf-ok-fg)' } : undefined}
    >
      {copied ? <Check size={12} /> : <Copy size={12} />}
    </button>
  )
}

export function Conversation({
  device,
  devices,
  commands,
  session,
  opened,
  headerSlot,
}: {
  device: Device
  devices: Device[]
  commands: Command[]
  session: Session
  opened: boolean
  headerSlot?: HTMLDivElement | null
  back: () => void
  onOpenDetails?: () => void
  onOpenProbe?: () => void
  onOpenMusic?: () => void
  onOpenTerminal?: (shell: TerminalShell) => void
}) {
  const isFreeChat = device.id === FREE_CHAT_ID
  const isWindowsDevice = !isFreeChat && !device.is_demo && device.platform === 'windows'
  const isLinuxDevice = !isFreeChat && !device.is_demo && device.platform === 'linux'
  const isAndroidDevice = !isFreeChat && !device.is_demo && device.platform === 'android'
  const isSSHDevice = isLinuxDevice && device.ssh_managed
  const isAgentAICapable = isWindowsDevice || isLinuxDevice || isAndroidDevice
  const terminalOnline = device.conn_state === 'online' || device.conn_state === 'unstable'

  const storedDraft = useDraftsStore(state => state.byDevice[device.id])
  const setStoredText = useDraftsStore(state => state.setText)
  const addStoredImages = useDraftsStore(state => state.addImages)
  const removeStoredImage = useDraftsStore(state => state.removeImage)
  const removeSentStoredImages = useDraftsStore(state => state.removeSentImages)
  const setStoredScrollTop = useDraftsStore(state => state.setScrollTop)
  const clearStoredDraft = useDraftsStore(state => state.clearDevice)
  const draft = storedDraft?.text ?? ''
  const pendingImages = storedDraft?.images ?? []
  const setDraft = (next: string | ((current: string) => string)) => {
    const current = useDraftsStore.getState().getDraft(device.id).text
    setStoredText(device.id, typeof next === 'function' ? next(current) : next)
  }

  const [slashDismissed, dismissSlash] = useState(false)
  const [mentionCursor, setMentionCursor] = useState<number | null>(null)
  const [mentionIndex, setMentionIndex] = useState(0)
  const [mentionDismissed, dismissMention] = useState(false)
  const mentionListID = useId()
  const activeMentionRef = useRef<HTMLButtonElement>(null)
  const mentionCaret = useRef<number | null>(null)
  const [imagePreview, setImagePreview] = useState<PendingImage | null>(null)
  const [imageError, setImageError] = useState('')
  const [preparing, setPreparing] = useState(false)
  const preparingRef = useRef(false)
  const [dragging, setDragging] = useState(false)
  const [clearConfirmOpen, setClearConfirmOpen] = useState(false)
  const scroller = useRef<HTMLDivElement>(null)
  const composerRef = useRef<HTMLTextAreaElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const restoredScroll = useRef(false)
  const pinned = useRef(storedDraft?.scrollTop === null || storedDraft?.scrollTop === undefined)
  const olderPosition = useRef<{ height: number; top: number } | null>(null)

  const client = useQueryClient()
  const key = messagesKey(device.id)
  const history = useInfiniteQuery({
    queryKey: key,
    initialPageParam: 0,
    queryFn: ({ pageParam, signal }) => api.messages(device.id, pageParam, signal),
    getNextPageParam: page => page.has_older ? page.messages[0]?.id : undefined,
  })
  const messages = (history.data?.pages ?? []).slice().reverse().flatMap(page => page.messages)
  const metrics = history.data?.pages[0]?.llm_session
  const sessionTitle = metrics && [
    `输入 ${metrics.session_tokens.toLocaleString()}`,
    `缓存 ${metrics.cached_tokens.toLocaleString()} (${(metrics.cache_hit_rate * 100).toFixed(0)}%)`,
    `压缩 ${metrics.compaction_count}`,
  ].join(' · ')

  const physicalDevices = useMemo(() => devices.filter(d => !d.is_demo && !d.revoked && d.id !== FREE_CHAT_ID), [devices])
  const mentionTokens = useMemo(() => deviceMentionTokens(physicalDevices), [physicalDevices])
  const mention = mentionCursor === null || mentionDismissed ? null : detectMentionQuery(draft, mentionCursor)
  const mentionQuery = mention?.query.toLowerCase() ?? ''
  const mentionOptions = mention
    ? physicalDevices
        .filter(d => d.id !== device.id && [d.name, d.group, d.os_version, d.id].some(field => field.toLowerCase().includes(mentionQuery)))
        .sort((a, b) => Number(b.conn_state === 'online') - Number(a.conn_state === 'online'))
    : []
  const activeMentionIndex = Math.min(mentionIndex, mentionOptions.length - 1)
  const activeMention = mentionOptions[activeMentionIndex]
  const availableCommands = isFreeChat ? [] : commands.filter(command => {
    if (device.is_demo) return command.capability !== 'screen.capture'
    return isWindowsDevice || isAndroidDevice || command.capability === 'device.info'
  })
  const prefix = draft.trim().toLowerCase()
  const suggestions = !activeMention && !slashDismissed && prefix.startsWith('/')
    ? availableCommands.filter(command => command.slash.startsWith(prefix))
    : []

  const send = useMutation({
    mutationFn: ({ text, images }: { text: string; images: PendingAttachment[] }) =>
      api.send(device.id, text, session.csrf_token, images.map(image => image.file)),
    onSuccess: async (_, { text, images }) => {
      setDraft(current => current.trim() === text ? '' : current)
      removeSentStoredImages(device.id, new Set(images.map(image => image.id)))
      pinned.current = true
      void client.invalidateQueries({ queryKey: key })
      if (isFreeChat) await client.invalidateQueries({ queryKey: devicesKey })
    },
  })

  const policy = useMutation({
    mutationFn: (autoApprove: boolean) => api.setDevicePolicy(device.id, autoApprove, session.csrf_token),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: devicesKey })
      void client.invalidateQueries({ queryKey: key })
    },
  })

  const ssh = useSSHConnection(device, session)
  const sshConnection = ssh.action
  const canDisconnectSSH = terminalOnline || ssh.status.data?.keep_connected || ssh.status.data?.phase === 'connecting' || ssh.status.data?.phase === 'authenticating'

  const clear = useMutation({
    mutationFn: () => api.clearMessages(device.id, session.csrf_token),
    onSuccess: async () => {
      if (isFreeChat) {
        clearStoredDraft(device.id)
        setMentionCursor(null)
        dismissMention(true)
        setImagePreview(null)
        setImageError('')
        send.reset()
      }
      await client.cancelQueries({ queryKey: key })
      client.setQueryData(key, { pages: [{ messages: [], has_older: false }], pageParams: [0] })
      notifications.show({ message: '记录已清空', color: 'teal' })
      void client.invalidateQueries({ queryKey: key })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => notifications.show({ message: errorText(err), color: 'red' }),
  })

  useLayoutEffect(() => {
    const input = composerRef.current
    if (!input) return
    input.style.height = 'auto'
    input.style.height = `${Math.min(input.scrollHeight, 150)}px`
  }, [draft])

  useLayoutEffect(() => {
    const caret = mentionCaret.current
    const input = composerRef.current
    if (caret === null || !input) return
    mentionCaret.current = null
    input.focus()
    input.setSelectionRange(caret, caret)
  }, [draft, mentionCursor])

  const activeMentionID = activeMention?.id
  useEffect(() => {
    if (activeMentionID) activeMentionRef.current?.scrollIntoView({ block: 'nearest' })
  }, [activeMentionID])

  useLayoutEffect(() => {
    const node = scroller.current
    if (!node) return
    if (!restoredScroll.current && history.isSuccess) {
      restoredScroll.current = true
      const savedTop = useDraftsStore.getState().getDraft(device.id).scrollTop
      if (savedTop !== null) {
        node.scrollTop = savedTop
        pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 56
        return
      }
    }
    if (olderPosition.current) {
      if (history.isFetchingNextPage) return
      node.scrollTop = olderPosition.current.top + node.scrollHeight - olderPosition.current.height
      olderPosition.current = null
    } else if (pinned.current) {
      node.scrollTop = node.scrollHeight
    }
  }, [device.id, history.data, history.isFetchingNextPage, history.isSuccess, opened, pendingImages.length])

  function submit(text: string) {
    const value = text.trim()
    if ((!value && pendingImages.length === 0) || send.isPending || clear.isPending || preparingRef.current) return
    if (!isFreeChat && pendingImages.length > 0 && (value.startsWith('/') || commands.some(command => command.title === value))) {
      setImageError('快捷指令不支持携带图片。')
      return
    }
    setImageError('')
    dismissSlash(true)
    dismissMention(true)
    send.mutate({ text: value, images: pendingImages })
  }

  async function addImages(files: File[]) {
    if (files.length === 0 || send.isPending || clear.isPending) return
    if (preparingRef.current) {
      setImageError('正在处理图片，请稍候。')
      return
    }
    preparingRef.current = true
    setPreparing(true)
    setImageError('')
    const added: PendingImage[] = []
    const errors = new Set<string>()
    try {
      for (const file of files) {
        if (pendingImages.length + added.length >= maxChatImages) {
          errors.add('单条消息最多 4 张图片。')
          break
        }
        try {
          added.push(await prepareChatImage(file))
        } catch (error) {
          errors.add(error instanceof Error ? error.message : '无法读取图片。')
        }
      }
      if (added.length > 0) addStoredImages(device.id, added)
      if (errors.size > 0) setImageError(Array.from(errors).join(' '))
    } finally {
      preparingRef.current = false
      setPreparing(false)
    }
  }

  function pasteImages(event: ClipboardEvent<HTMLTextAreaElement>) {
    const files = Array.from(event.clipboardData.items).flatMap(item => {
      const file = item.kind === 'file' ? item.getAsFile() : null
      return file ? [file] : []
    })
    if (files.length === 0) return
    event.preventDefault()
    const text = event.clipboardData.getData('text/plain')
    if (text) {
      const input = event.currentTarget
      const selected = input.selectionEnd - input.selectionStart
      input.setRangeText(text.slice(0, input.maxLength - input.value.length + selected), input.selectionStart, input.selectionEnd, 'end')
      setDraft(input.value)
      dismissSlash(false)
      updateMention(input, true)
    }
    void addImages(files)
  }

  function dragImages(event: DragEvent<HTMLDivElement>) {
    if (!event.dataTransfer.types.includes('Files')) return
    event.preventDefault()
    const blocked = send.isPending || clear.isPending || preparing
    event.dataTransfer.dropEffect = blocked ? 'none' : 'copy'
    setDragging(!blocked)
  }

  function dropImages(event: DragEvent<HTMLDivElement>) {
    if (!event.dataTransfer.types.includes('Files')) return
    event.preventDefault()
    setDragging(false)
    void addImages(Array.from(event.dataTransfer.files))
  }

  function submitForm(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    submit(draft)
  }

  function composerKey(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return
    if (activeMention) {
      switch (event.key) {
        case 'ArrowDown':
        case 'ArrowUp': {
          event.preventDefault()
          const offset = event.key === 'ArrowDown' ? 1 : -1
          setMentionIndex((activeMentionIndex + offset + mentionOptions.length) % mentionOptions.length)
          return
        }
        case 'Escape':
          event.preventDefault()
          dismissMention(true)
          return
        case 'Tab':
        case 'Enter':
          if (event.shiftKey) break
          event.preventDefault()
          completeMention(activeMention)
          return
      }
    }
    if (event.key === 'Escape') dismissSlash(true)
    if (event.key !== 'Enter' || event.shiftKey) return
    event.preventDefault()
    submit(suggestions.length === 1 ? suggestions[0].slash : draft)
  }

  function updateMention(input: HTMLTextAreaElement, edited = false) {
    const cursor = input.selectionStart === input.selectionEnd ? input.selectionStart : null
    if (edited || cursor !== mentionCursor) {
      setMentionCursor(cursor)
      setMentionIndex(0)
      dismissMention(false)
    }
  }

  function completeMention(target: Device) {
    const input = composerRef.current
    if (!input || !mention) return
    const name = mentionTokens.get(target.name)?.id === target.id ? target.name : target.id
    const replacement = '@' + name + ' '
    const suffix = draft.slice(mention.end)
    const next = draft.slice(0, mention.start) + replacement + (suffix.startsWith(' ') ? suffix.slice(1) : suffix)
    if (next.length > input.maxLength) return
    const caret = mention.start + replacement.length
    mentionCaret.current = caret
    setDraft(next)
    setMentionCursor(caret)
    setMentionIndex(0)
    dismissMention(true)
  }

  function loadOlder() {
    const node = scroller.current
    if (!node || history.isFetchingNextPage) return
    olderPosition.current = { height: node.scrollHeight, top: node.scrollTop }
    pinned.current = false
    void history.fetchNextPage()
  }

  const canSend = Boolean(draft.trim() || pendingImages.length > 0) && !clear.isPending && !preparing

  const deviceChatActions = (
    <>
      {device.task_state === 'running' && (
        <MfBadge size="sm" tone="info">
          <MfSpinner size={10} />
          执行中
        </MfBadge>
      )}

      {isSSHDevice && (
        <MfButton
          size="xs"
          variant={terminalOnline ? 'ok' : 'default'}
          loading={sshConnection.isPending}
          disabled={device.revoked}
          leftIcon={terminalOnline ? <PlugZap size={13} /> : <Plug size={13} />}
          onClick={() => sshConnection.mutate(canDisconnectSSH ? 'disconnect' : 'connect')}
        >
          {canDisconnectSSH ? '断开' : '连接'}
        </MfButton>
      )}

      {isAgentAICapable && !device.revoked && (
        <MfButton
          size="xs"
          disabled={policy.isPending}
          title={device.auto_approve ? '免确认执行（点击切换）' : '敏感操作需确认（点击切换）'}
          leftIcon={device.auto_approve ? <Zap size={12} /> : <Shield size={12} />}
          style={device.auto_approve ? { background: 'var(--mf-warn-bg)', color: 'var(--mf-warn-fg)', borderColor: 'transparent' } : undefined}
          onClick={() => policy.mutate(!device.auto_approve)}
        >
          {device.auto_approve ? '免确认' : '需确认'}
        </MfButton>
      )}

      {device.battery_pct !== null && (
        <div className="hidden sm:inline-flex">
          <Battery device={device} />
        </div>
      )}

      <button
        type="button"
        className="mf-icon-btn sm ghost"
        title="清空记录"
        aria-label="清空记录"
        disabled={clear.isPending}
        onClick={() => setClearConfirmOpen(true)}
      >
        <Trash2 size={15} />
      </button>
    </>
  )

  return (
    <div className="flex h-full min-h-0 flex-col">
      {!isFreeChat && headerSlot && createPortal(deviceChatActions, headerSlot)}

      {isFreeChat && (
        <div
          className="flex flex-none items-center justify-between gap-3 border-b px-4 py-2.5"
          style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
        >
          <div className="flex min-w-0 items-center gap-2">
            <DeviceIcon device={device} size="sm" />
            <span
              className="truncate text-[14px] font-semibold"
              style={{ color: 'var(--mf-ink)' }}
              title={sessionTitle || device.name}
            >
              {device.name}
            </span>
            <MfBadge size="sm" tone="info" className="hidden sm:inline-flex">{device.os_version}</MfBadge>
            {device.task_state === 'running' && (
              <MfBadge size="sm" tone="info">
                <MfSpinner size={10} />
                思考中
              </MfBadge>
            )}
          </div>

          <div className="flex flex-none items-center gap-1.5">
            <button
              type="button"
              className="mf-icon-btn sm ghost"
              title="清空记录"
              aria-label="清空记录"
              disabled={clear.isPending}
              onClick={() => setClearConfirmOpen(true)}
            >
              <Trash2 size={15} />
            </button>
          </div>
        </div>
      )}

      {isSSHDevice && !device.revoked && (
        <div className="flex-none px-4 pt-2.5">
          <SSHFeedback connection={ssh} busy={sshConnection.isPending} />
        </div>
      )}

      <div
        ref={scroller}
        className="min-h-0 flex-1 overflow-y-auto"
        onScroll={event => {
          const node = event.currentTarget
          pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 56
          setStoredScrollTop(device.id, node.scrollTop)
        }}
      >
        <div className="mx-auto flex max-w-[840px] flex-col gap-3 p-3 sm:p-4" aria-label="对话记录">
          {history.hasNextPage && (
            <div className="flex justify-center">
              <MfButton
                variant="ghost"
                size="xs"
                leftIcon={<ArrowUp size={13} />}
                loading={history.isFetchingNextPage}
                onClick={loadOlder}
              >
                加载更早消息
              </MfButton>
            </div>
          )}

          {history.isPending && (
            <div className="flex justify-center py-8"><MfSpinner size={18} /></div>
          )}

          {history.isError && (
            <div className="flex flex-col items-center gap-2 py-8">
              <div className="text-[13px]" style={{ color: 'var(--mf-danger-fg)' }}>{errorText(history.error)}</div>
              <MfButton size="xs" onClick={() => void history.refetch()}>重试</MfButton>
            </div>
          )}

          {history.isSuccess && messages.length === 0 && (
            <div className="flex justify-center py-8">
              <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>发送消息开始对话</span>
            </div>
          )}

          {messages.map(message => (
            <MessageItem key={message.id} message={message} device={device} session={session} mentionTokens={mentionTokens} />
          ))}
        </div>
      </div>

      <div
        className="gh-safe-bottom flex-none border-t px-2.5 py-2.5 sm:px-4"
        style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
        onDragOver={dragImages}
        onDragLeave={event => {
          if (!(event.relatedTarget instanceof Node) || !event.currentTarget.contains(event.relatedTarget)) setDragging(false)
        }}
        onDrop={dropImages}
      >
        <div className="relative mx-auto max-w-[840px]">
          {(activeMention || suggestions.length > 0) && (
            <div
              className="absolute bottom-full left-0 right-0 z-20 mb-2 max-h-[220px] overflow-y-auto rounded-[12px] border p-1"
              style={{
                background: 'var(--mf-card)',
                borderColor: 'var(--mf-border)',
                boxShadow: 'var(--mf-shadow-lg)',
              }}
            >
              {activeMention && (
                <div id={mentionListID} className="flex flex-col gap-0.5" role="listbox" aria-label="引用设备">
                  {mentionOptions.map((target, index) => (
                    <button
                      key={target.id}
                      id={`${mentionListID}-${index}`}
                      type="button"
                      role="option"
                      tabIndex={-1}
                      ref={index === activeMentionIndex ? activeMentionRef : undefined}
                      aria-selected={index === activeMentionIndex}
                      onPointerDown={e => e.preventDefault()}
                      onClick={() => completeMention(target)}
                      className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-[8px] border-0 px-2.5 py-1.5 text-left transition-colors"
                      style={{
                        background: index === activeMentionIndex ? 'var(--mf-info-bg)' : 'transparent',
                        color: 'var(--mf-ink)',
                      }}
                    >
                      <div className="flex min-w-0 items-center gap-2">
                        <DeviceIcon device={target} size="sm" />
                        <span className="truncate text-[13px] font-medium">{target.name}</span>
                        {target.group && (
                          <span className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>{target.group}</span>
                        )}
                      </div>
                      <Connection state={target.conn_state} />
                    </button>
                  ))}
                </div>
              )}

              {suggestions.length > 0 && (
                <div className="flex flex-col gap-0.5">
                  {suggestions.map(command => (
                    <button
                      key={command.slash}
                      type="button"
                      disabled={send.isPending || preparing}
                      onClick={() => submit(command.slash)}
                      className="flex w-full cursor-pointer items-center justify-between rounded-[8px] border-0 bg-transparent px-2.5 py-1.5 text-left transition-colors hover:bg-[var(--mf-card-subtle)] disabled:opacity-50"
                      style={{ color: 'var(--mf-ink)' }}
                    >
                      <span className="flex items-center gap-2 text-[13px]">
                        <Terminal size={14} style={{ color: 'var(--mf-muted)' }} />
                        {command.title}
                      </span>
                      <code
                        className="rounded-[5px] px-1.5 py-0.5 text-[11.5px]"
                        style={{ background: 'var(--mf-card-subtle)', color: 'var(--mf-muted)', fontFamily: 'var(--mf-mono)' }}
                      >
                        {command.slash}
                      </code>
                    </button>
                  ))}
                </div>
              )}
            </div>
          )}

          <div className="flex flex-col gap-1.5">
            {availableCommands.length > 0 && (
              <div className="flex items-center gap-1.5 overflow-x-auto pb-0.5">
                {availableCommands.map(command => {
                  const Icon = commandIcons[command.capability]
                  return (
                    <MfButton
                      key={command.slash}
                      size="xs"
                      className="flex-none !rounded-full"
                      leftIcon={<Icon size={12} />}
                      disabled={send.isPending || preparing}
                      onClick={() => submit(command.slash)}
                    >
                      {command.title}
                    </MfButton>
                  )
                })}
              </div>
            )}

            {(imageError || send.isError) && (
              <div className="text-[12px]" style={{ color: 'var(--mf-danger-fg)' }} role="alert">
                {imageError || errorText(send.error)}
              </div>
            )}

            <form onSubmit={submitForm}>
              <div
                className="rounded-[16px] border p-2 transition-colors"
                style={{
                  borderColor: dragging ? 'var(--mf-accent)' : 'var(--mf-border)',
                  background: dragging ? 'var(--mf-info-bg)' : 'var(--mf-card-subtle)',
                }}
              >
                <div className="flex flex-col gap-2">
                  {pendingImages.length > 0 && (
                    <div className="flex flex-wrap gap-2">
                      {pendingImages.map(image => (
                        <div key={image.id} className="relative">
                          <button
                            type="button"
                            className="block cursor-pointer border-0 bg-transparent p-0"
                            onClick={() => setImagePreview(image)}
                            aria-label={'预览 ' + image.file.name}
                          >
                            <img
                              src={image.preview}
                              alt={image.file.name}
                              className="h-[56px] w-[56px] rounded-[8px] object-cover"
                            />
                          </button>
                          <button
                            type="button"
                            disabled={send.isPending}
                            aria-label={'移除 ' + image.file.name}
                            onClick={() => { removeStoredImage(device.id, image.id); setImageError('') }}
                            className="absolute -top-1.5 -right-1.5 flex h-[18px] w-[18px] cursor-pointer items-center justify-center rounded-full border-0 p-0 disabled:opacity-50"
                            style={{ background: 'var(--mf-primary)', color: 'var(--mf-primary-fg)' }}
                          >
                            <X size={11} />
                          </button>
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="flex items-end gap-2">
                    <input
                      ref={fileInputRef}
                      type="file"
                      multiple
                      accept={acceptedChatImages}
                      className="hidden"
                      onChange={e => {
                        const files = e.currentTarget.files ? Array.from(e.currentTarget.files) : []
                        e.currentTarget.value = ''
                        if (files.length > 0) void addImages(files)
                      }}
                    />
                    <button
                      type="button"
                      className="mf-icon-btn ghost !rounded-full"
                      title="添加图片"
                      aria-label="添加图片"
                      disabled={send.isPending || clear.isPending || preparing}
                      onClick={() => fileInputRef.current?.click()}
                    >
                      {preparing ? <MfSpinner size={16} /> : <Plus size={18} />}
                    </button>

                    <textarea
                      ref={composerRef}
                      rows={1}
                      maxLength={2000}
                      aria-label="消息内容"
                      aria-controls={activeMention ? mentionListID : undefined}
                      aria-activedescendant={activeMention ? `${mentionListID}-${activeMentionIndex}` : undefined}
                      placeholder={isFreeChat ? '输入消息，@ 引用设备' : '输入指令或任务，@ 引用设备，/ 快捷指令'}
                      value={draft}
                      className="min-w-0 flex-1 resize-none border-0 bg-transparent px-1 py-1.5 text-[13.5px] leading-relaxed outline-none"
                      style={{ color: 'var(--mf-ink)', maxHeight: 150, fontFamily: 'inherit' }}
                      onChange={event => {
                        setDraft(event.currentTarget.value)
                        dismissSlash(false)
                        updateMention(event.currentTarget, true)
                        setImageError('')
                      }}
                      onSelect={event => updateMention(event.currentTarget)}
                      onFocus={event => updateMention(event.currentTarget)}
                      onBlur={() => setMentionCursor(null)}
                      onKeyDown={composerKey}
                      onPaste={pasteImages}
                    />

                    <button
                      type="submit"
                      disabled={!canSend || send.isPending}
                      aria-label="发送"
                      className="flex h-[34px] w-[34px] flex-none cursor-pointer items-center justify-center rounded-full border-0 transition-opacity disabled:cursor-not-allowed disabled:opacity-45"
                      style={{ background: 'var(--mf-primary)', color: 'var(--mf-primary-fg)' }}
                    >
                      {send.isPending ? <MfSpinner size={15} /> : <Send size={15} />}
                    </button>
                  </div>
                </div>
              </div>
            </form>
          </div>
        </div>
      </div>

      {imagePreview && (
        <ImagePreview src={imagePreview.preview} name={imagePreview.file.name} close={() => setImagePreview(null)} />
      )}

      <MfModal
        opened={clearConfirmOpen}
        onClose={() => setClearConfirmOpen(false)}
        title={`清空「${device.name}」对话`}
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
            将清除所有聊天记录、附件与当前模型上下文，无法恢复。
          </p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setClearConfirmOpen(false)}>取消</MfButton>
            <MfButton
              size="sm"
              variant="danger-solid"
              loading={clear.isPending}
              onClick={() => {
                setClearConfirmOpen(false)
                clear.mutate()
              }}
            >
              确认清空
            </MfButton>
          </div>
        </div>
      </MfModal>
    </div>
  )
}

function MessageItem({
  message,
  device,
  session,
  mentionTokens,
}: {
  message: Message
  device: Device
  session: Session
  mentionTokens: ReadonlyMap<string, Device | null>
}) {
  const time = timeFormat.format(message.created_at)

  if (message.type === 'system') {
    return (
      <div className="flex justify-center">
        <span className="text-center text-[12px]" style={{ color: 'var(--mf-muted)' }}>
          {time} · {message.text}
        </span>
      </div>
    )
  }

  if (message.type === 'task_card') return <TaskMessage card={message.payload} device={device} session={session} />
  if (message.type === 'status_card') return <StatusMessage card={message.payload} />
  if (message.type === 'media') return <ScreenshotMessage card={message.payload} />
  if (message.type === 'confirm_card') return <ConfirmationMessage card={message.payload} device={device} session={session} />

  const text = message.sender === 'user' ? renderDeviceMentions(message.text, mentionTokens, device.id) : message.text

  if (message.sender === 'user' && message.payload) {
    return <UserImageMessage text={text} time={time} images={message.payload.attachments} />
  }

  if (message.sender === 'agent') {
    return (
      <div className="max-w-[96%] sm:max-w-[85%]">
        <div className="mf-card !rounded-[14px] !p-3.5">
          <MarkdownContent text={message.text} />
          <div className="mt-1.5 flex items-center justify-between gap-2">
            <span className="text-[11.5px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>{time}</span>
            <InlineCopyButton value={message.text} ariaLabel="复制消息" />
          </div>
        </div>
      </div>
    )
  }

  return (
    <div className="ml-auto max-w-[90%] sm:max-w-[78%]">
      <div
        className="rounded-[14px] px-3.5 py-2.5 shadow-sm"
        style={{ background: 'var(--mf-primary)', color: 'var(--mf-primary-fg)' }}
      >
        <div className="text-[13.5px] whitespace-pre-wrap break-words">{text}</div>
        <div className="mt-1 text-right text-[10.5px] opacity-75 tabular-nums">{time}</div>
      </div>
    </div>
  )
}

function UserImageMessage({ text, time, images }: { text: ReactNode; time: string; images: MediaCard[] }) {
  const [previewID, setPreviewID] = useState<string | null>(null)
  const selected = images.find(image => image.id === previewID)
  const full = selected ? api.attachment(selected.id, 'content') : ''

  return (
    <div className="ml-auto max-w-[90%] sm:max-w-[78%]">
      <div
        className="rounded-[14px] px-3.5 py-2.5 shadow-sm"
        style={{ background: 'var(--mf-primary)', color: 'var(--mf-primary-fg)' }}
      >
        <div className="flex flex-col gap-2">
          {text && <div className="text-[13.5px] whitespace-pre-wrap break-words">{text}</div>}
          {images.length > 0 ? (
            <div className="flex flex-wrap gap-2">
              {images.map(image => (
                <button
                  key={image.id}
                  type="button"
                  className="block cursor-pointer border-0 bg-transparent p-0"
                  aria-label={'预览 ' + image.name}
                  onClick={() => setPreviewID(image.id)}
                >
                  <img
                    src={api.attachment(image.id, 'thumb')}
                    alt={image.name}
                    className="h-[84px] w-[84px] rounded-[8px] object-cover"
                  />
                </button>
              ))}
            </div>
          ) : !text && <div className="text-[12px] opacity-80">图片已过期</div>}
          <div className="text-right text-[10.5px] opacity-75 tabular-nums">{time}</div>
        </div>
      </div>
      {selected && <ImagePreview src={full} name={selected.name} download={full + '?download=1'} close={() => setPreviewID(null)} />}
    </div>
  )
}

function TaskMessage({ card, device, session }: { card: TaskCard; device: Device; session: Session }) {
  const client = useQueryClient()
  const control = useMutation({
    mutationFn: (action: TaskAction) => api.taskControl(device.id, card.id, action, session.csrf_token),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: messagesKey(device.id) })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })
  const [now, setNow] = useState(Date.now)
  const ticking = ['running', 'paused', 'waiting_user', 'cancelling'].includes(card.state)
  useEffect(() => {
    if (!ticking) return
    const timer = window.setInterval(() => setNow(Date.now()), 500)
    return () => window.clearInterval(timer)
  }, [ticking])

  const controllable = !device.is_demo && card.source !== 'chat'
  const awaitingForce = controllable && card.lane === 'ui' && card.control !== 'force' && ticking &&
    (card.stalled || (card.state === 'cancelling' && card.cancel_at !== null && now >= card.cancel_at + 5000))
  const canCancel = controllable && ['queued', 'dispatched', 'running', 'paused', 'waiting_user'].includes(card.state)
  const offline = device.conn_state === 'offline' || device.conn_state === 'sleeping'
  let queueText = '等待执行'
  if (offline && !(device.ssh_managed && card.source === 'brain')) {
    queueText = '设备离线 · ' + timeFormat.format(card.expires_at) + ' 到期'
  } else if (!device.is_demo && !device.task_protocol) {
    queueText = '等待设备接入任务协议'
  }

  const remoteSteps = card.timeline.filter(event => event.step_key === 'remote_tool')
  const runningRemoteSteps = remoteSteps.filter(event => event.status === 'running')
  const toolSteps = card.timeline.filter(event => event.step_key.startsWith('tool:'))
  const activeTool = toolSteps.find(event => pendingToolStates.has(event.status))
  const needsReview = toolSteps.some(event => event.status === 'unknown')
  const canRetry = card.source !== 'chat' && !needsReview && (card.state === 'failed' || card.state === 'expired')
  const showLocalSteps = remoteSteps.length === 0 || card.timeline.some(event => event.attempt > 0)
  const stepTotal = toolSteps.length > 0 ? toolSteps.length + remoteSteps.length + 1
    : (showLocalSteps ? card.step_total : 0) + remoteSteps.length
  const stepIndex = toolSteps.length > 0
    ? card.state === 'succeeded' ? stepTotal : [...toolSteps, ...remoteSteps].filter(event => event.status === 'succeeded').length
    : (showLocalSteps ? card.step_index : 0) + remoteSteps.length - runningRemoteSteps.length
  const remoteLabel = runningRemoteSteps.map(event => event.step_name).join(' · ')
  const subtitle = card.state === 'queued' ? queueText
    : card.state === 'running' && activeTool ? `${activeTool.step_name} · ${activeTool.detail}`
    : remoteLabel || (showLocalSteps ? card.step_name : remoteSteps.at(-1)?.step_name)
  const elapsed = card.started_at === null ? null : Math.max(card.elapsed_ms, (card.finished_at ?? now) - card.started_at) / 1000
  const pendingText = { pause: '暂停中', resume: '继续中', cancel: '终止中', force: '强制终止中' }
  const error = card.error_code && card.state === 'failed' ? taskErrors[card.error_code] ?? card.error_code : null

  const badgeTone: 'ok' | 'danger' | 'info' | 'warn' | 'muted' =
    card.state === 'succeeded' ? 'ok'
      : card.state === 'failed' ? 'danger'
      : card.state === 'running' ? 'info'
      : ['queued', 'paused', 'waiting_user', 'cancelling', 'expired', 'unknown'].includes(card.state) ? 'warn'
      : 'muted'

  const progressTone: 'ok' | 'danger' | 'warn' | 'accent' =
    card.state === 'succeeded' ? 'ok'
      : card.state === 'failed' ? 'danger'
      : ['queued', 'paused', 'waiting_user', 'cancelling', 'expired', 'unknown'].includes(card.state) ? 'warn'
      : 'accent'

  const pct = stepTotal > 0 ? Math.min(100, Math.round((stepIndex / stepTotal) * 100)) : 0
  const hasActions = (controllable && !card.control && (card.state === 'running' || card.state === 'paused'))
    || canCancel || (device.is_demo && card.state === 'queued')
    || awaitingForce || canRetry
  const defaultOpen = remoteSteps.length > 0 || needsReview || toolSteps.some(event => event.status === 'failed')
  const [stepsOpen, setStepsOpen] = useState(defaultOpen)

  return (
    <div className="mf-card max-w-full sm:max-w-[85%] !rounded-[14px] !p-3.5">
      <div className="flex flex-col gap-2.5">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <span className="truncate text-[13.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>{card.title}</span>
            {device.is_demo && <MfBadge size="sm" tone="muted">模拟</MfBadge>}
          </div>
          <div className="flex flex-none items-center gap-2">
            {elapsed !== null && (
              <span className="text-[11.5px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>{elapsed.toFixed(1)}s</span>
            )}
            <MfBadge size="sm" tone={badgeTone}>
              {card.control ? pendingText[card.control] : stateText[card.state]}
            </MfBadge>
          </div>
        </div>

        {stepTotal > 0 && (
          <div className="flex flex-col gap-1">
            <MfProgress value={pct} tone={progressTone} />
            {subtitle && (
              <div className="truncate text-[12px]" style={{ color: 'var(--mf-muted)' }}>{subtitle}</div>
            )}
          </div>
        )}

        {card.stalled && (
          <MfAlert tone="warn" icon={<CircleAlert size={14} />} className="!py-1.5">
            <span className="text-[12px]">暂未收到任务心跳</span>
          </MfAlert>
        )}

        {(control.isError || error) && (
          <MfAlert tone="danger" icon={<CircleAlert size={14} />} className="!py-1.5">
            <span className="text-[12px]">{control.isError ? errorText(control.error) : error}</span>
          </MfAlert>
        )}

        {card.timeline.length > 0 && (
          <div
            className="overflow-hidden rounded-[10px] border"
            style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
          >
            <button
              type="button"
              className="flex w-full cursor-pointer items-center justify-between border-0 bg-transparent px-3 py-2 text-left text-[12px] font-medium"
              style={{ color: 'var(--mf-ink)' }}
              aria-expanded={stepsOpen}
              onClick={() => setStepsOpen(v => !v)}
            >
              <span>执行步骤 ({card.timeline.length})</span>
              <ChevronDown
                size={14}
                style={{
                  color: 'var(--mf-muted)',
                  transform: stepsOpen ? 'rotate(180deg)' : undefined,
                  transition: 'transform 0.16s ease',
                }}
              />
            </button>
            {stepsOpen && (
              <div
                className="border-t px-3 py-2.5"
                style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
              >
                <div className="relative flex flex-col gap-2 pl-4">
                  <span
                    className="pointer-events-none absolute top-1.5 bottom-1.5 left-[5px] w-[1.5px]"
                    style={{ background: 'var(--mf-border)' }}
                  />
                  {card.timeline.map(event => {
                    const tool = event.step_key.startsWith('tool:')
                    const pending = tool && pendingToolStates.has(event.status)
                    const duration = pending ? Math.max(event.elapsed_ms, (card.finished_at ?? now) - event.created_at) : event.elapsed_ms
                    const label = tool
                      ? [event.step_name, event.status === 'failed' && '失败', event.detail || stepText[event.status]]
                      : [event.step_name, event.detail !== event.step_name && event.detail, event.step_name && stepText[event.status]]
                    const meta = tool || ((event.attempt > 0 || event.step_key === 'remote_tool') && event.status !== 'running')
                      ? `${(duration / 1000).toFixed(2)}s`
                      : timeFormat.format(event.created_at)
                    const dotColor = event.status === 'succeeded'
                      ? 'var(--mf-ok-fg)'
                      : event.status === 'failed'
                        ? 'var(--mf-danger)'
                        : 'var(--mf-accent)'
                    return (
                      <div key={event.seq} className="relative flex items-start justify-between gap-2">
                        <span
                          className="absolute -left-[15px] top-1.5 h-[9px] w-[9px] rounded-full"
                          style={{ background: dotColor }}
                        />
                        <span className="text-[12px] break-words" style={{ color: 'var(--mf-ink)' }}>
                          {label.filter(Boolean).join(' · ')}
                        </span>
                        <span
                          className="flex-none text-[10.5px] tabular-nums"
                          style={{ color: 'var(--mf-muted)' }}
                        >
                          {meta}
                        </span>
                      </div>
                    )
                  })}
                </div>
              </div>
            )}
          </div>
        )}

        {hasActions && (
          <div className="flex flex-wrap items-center justify-end gap-1.5">
            {controllable && !card.control && card.state === 'running' && (
              <MfButton size="xs" disabled={control.isPending} onClick={() => control.mutate('pause')}>暂停</MfButton>
            )}
            {controllable && !card.control && card.state === 'paused' && (
              <MfButton size="xs" variant="accent" disabled={control.isPending} onClick={() => control.mutate('resume')}>继续</MfButton>
            )}
            {(canCancel || (device.is_demo && card.state === 'queued')) && (
              <MfButton size="xs" variant="danger" disabled={control.isPending} onClick={() => control.mutate('cancel')}>
                {card.state === 'queued' ? '撤回' : '终止'}
              </MfButton>
            )}
            {awaitingForce && (
              <MfButton size="xs" variant="danger-solid" disabled={control.isPending} onClick={() => control.mutate('force')}>
                强制终止
              </MfButton>
            )}
            {canRetry && (
              <MfButton size="xs" variant="primary" disabled={control.isPending} onClick={() => control.mutate('retry')}>重试</MfButton>
            )}
          </div>
        )}
      </div>
    </div>
  )
}

function StatusMessage({ card }: { card: StatusCard }) {
  const android = card.android
  const memory = android?.memory ?? card.memory
  const size = (bytes: number) => (bytes / (1024 ** 3)).toFixed(1) + ' GiB'

  const rows: [string, string][] = [
    ['电量', card.battery_pct === null ? '—' : `${card.battery_pct}%${card.charging ? ' (充电中)' : ''}`],
    ['系统', `${card.os_version} · ${card.arch}`],
    [android ? '屏幕' : '桌面', desktops[card.desktop_state]],
  ]
  if (memory) rows.push(['可用内存', `${size(memory.available_bytes)} / ${size(memory.total_bytes)}`])
  if (android) {
    rows.push(['Root', android.root_manager])
    rows.push(['无障碍', helpers[android.helper_state]])
    if (android.battery_temp_c !== undefined) rows.push(['电池温度', `${android.battery_temp_c.toFixed(1)} °C`])
    rows.push(['CPU', `${android.logical_cpu_count} 核${android.cpu_pct !== undefined ? ` · ${android.cpu_pct.toFixed(1)}%` : ''}`])
    android.disks?.forEach(disk => rows.push([disk.drive, `${size(disk.free_bytes)} / ${size(disk.total_bytes)}`]))
    if (android.local_ips?.length) rows.push(['本机 IP', android.local_ips.join('、')])
  }

  return (
    <div className="mf-card max-w-full sm:max-w-[80%] !rounded-[14px] !p-3.5">
      <div className="flex flex-col gap-2.5">
        <div className="flex items-center gap-2" style={{ color: 'var(--mf-ink)' }}>
          {card.battery_pct === null ? <Info size={16} /> : <BatteryCharging size={16} />}
          <span className="text-[13.5px] font-semibold">{card.title}</span>
        </div>
        <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-2">
          {rows.map(([k, v]) => (
            <div key={k} className="flex items-baseline gap-2 min-w-0">
              <span className="w-[64px] flex-none text-[12px]" style={{ color: 'var(--mf-muted)' }}>{k}</span>
              <span className="truncate text-[12.5px]" style={{ color: 'var(--mf-ink)' }}>{v}</span>
            </div>
          ))}
        </div>
      </div>
    </div>
  )
}

function ScreenshotMessage({ card }: { card: MediaCard }) {
  const [preview, setPreview] = useState(false)
  const full = api.attachment(card.id, 'content')

  return (
    <div className="mf-card max-w-[420px] !rounded-[14px] !p-2.5">
      <div className="flex flex-col gap-1.5">
        <button
          type="button"
          className="block cursor-pointer border-0 bg-transparent p-0"
          aria-label="预览截图"
          onClick={() => setPreview(true)}
        >
          <img
            src={api.attachment(card.id, 'thumb')}
            alt="屏幕截图"
            className="max-h-[260px] w-full rounded-[10px] object-contain"
          />
        </button>
        <div className="flex items-center justify-between px-1">
          <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
            {card.device_name ? `[${card.device_name}] ` : ''}{Math.max(1, Math.round(card.size / 1024))} KB
          </span>
          <a
            href={full + '?download=1'}
            download={card.name}
            className="inline-flex items-center gap-1 text-[12px] font-medium hover:underline"
            style={{ color: 'var(--mf-accent)' }}
          >
            <Download size={13} />
            下载
          </a>
        </div>
      </div>
      {preview && <ImagePreview src={full} name={card.name} title="截图预览" download={full + '?download=1'} close={() => setPreview(false)} />}
    </div>
  )
}

function ImagePreview({
  src,
  name,
  title = '图片预览',
  download,
  close,
}: {
  src: string
  name: string
  title?: string
  download?: string
  close: () => void
}) {
  return (
    <MfModal opened onClose={close} title={title} size="xl">
      <div className="flex flex-col gap-3">
        <img
          src={src}
          alt={name}
          className="max-h-[72vh] w-full rounded-[10px] object-contain"
        />
        {download && (
          <div className="flex justify-end">
            <a
              href={download}
              download={name}
              className="mf-btn sm no-underline"
            >
              <Download size={14} />
              下载原图
            </a>
          </div>
        )}
      </div>
    </MfModal>
  )
}

function ConfirmationMessage({ card, device, session }: { card: ConfirmCard; device: Device; session: Session }) {
  const client = useQueryClient()
  const decision = useMutation({
    mutationFn: (approve: boolean) => api.confirm(device.id, card.id, approve, session.csrf_token),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: messagesKey(device.id) })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })
  const approveAll = useMutation({
    mutationFn: () => api.setDevicePolicy(device.id, true, session.csrf_token),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: messagesKey(device.id) })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })

  const busy = decision.isPending || approveAll.isPending
  const crossDevice = Boolean(card.target_device_id && card.target_device_id !== device.id)
  const status = { pending: '待确认', approved: '已确认', denied: '已拒绝', cancelled: '已关闭' }[card.decision]
  const tone: 'warn' | 'ok' | 'muted' = card.decision === 'pending' ? 'warn' : card.decision === 'approved' ? 'ok' : 'muted'
  const title = card.device_name ? `[${card.device_name}] 操作确认` : '操作确认'

  return (
    <div
      className="mf-card max-w-full sm:max-w-[85%] !rounded-[14px] !p-3.5"
      style={{ borderColor: card.decision === 'pending' ? 'var(--mf-warn)' : undefined }}
    >
      <div className="flex flex-col gap-2.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <CircleAlert size={16} style={{ color: 'var(--mf-warn)' }} />
            <span className="text-[13.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>{title}</span>
          </div>
          <MfBadge size="sm" tone={tone}>{status}</MfBadge>
        </div>

        {crossDevice && (
          <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
            目标设备：
            <code
              className="rounded-[5px] px-1.5 py-0.5 text-[11.5px]"
              style={{ background: 'var(--mf-card-subtle)', color: 'var(--mf-ink)', fontFamily: 'var(--mf-mono)' }}
            >
              {card.target_device_id}
            </code>
          </div>
        )}
        <div className="text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>{card.summary}</div>

        {card.attachment_id && (
          <a href={api.attachment(card.attachment_id, 'content')} target="_blank" rel="noreferrer" className="block">
            <img
              src={api.attachment(card.attachment_id, 'thumb')}
              alt="操作截图"
              className="max-h-[200px] rounded-[10px] object-contain"
            />
          </a>
        )}

        {card.decision === 'pending' && (
          <div className="flex flex-wrap items-center justify-end gap-2">
            <MfButton size="sm" disabled={busy} onClick={() => decision.mutate(false)}>拒绝</MfButton>
            {!crossDevice && !card.device_name && device.id !== FREE_CHAT_ID && !device.revoked && (
              <MfButton
                size="sm"
                disabled={busy}
                style={{ background: 'var(--mf-warn-bg)', color: 'var(--mf-warn-fg)', borderColor: 'transparent' }}
                onClick={() => approveAll.mutate()}
              >
                确认并免确认
              </MfButton>
            )}
            <MfButton size="sm" variant="primary" disabled={busy} onClick={() => decision.mutate(true)}>确认执行</MfButton>
          </div>
        )}

        {(decision.isError || approveAll.isError) && (
          <MfAlert tone="danger">{errorText(decision.error ?? approveAll.error)}</MfAlert>
        )}
      </div>
    </div>
  )
}
