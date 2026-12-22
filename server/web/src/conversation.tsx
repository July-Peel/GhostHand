import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { ClipboardEvent, DragEvent, FormEvent, KeyboardEvent, ReactNode } from 'react'
import { useInfiniteQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { Activity, ArrowLeft, ArrowUp, BatteryCharging, Camera, Check, CircleAlert, Copy, Download, Info, LoaderCircle, Music2, Plug, PlugZap, Plus, Shield, Terminal, Trash2, X, Zap } from 'lucide-react'
import { api, devicesKey, errorText, FREE_CHAT_ID, messagesKey } from './api'
import type { Command, ConfirmCard, Device, MediaCard, Message, Session, StatusCard, TaskAction, TaskCard } from './api'
import { Battery, Connection, Details, DeviceIcon, Panel, desktops, helpers } from './device-ui'
import { detectMentionQuery, deviceMentionTokens, renderDeviceMentions } from './device-mentions'
import { BrowserExtensionSection, DeviceOperations, SSHSection } from './agent-ui'
import { agentAPI, connectionKey, sshKey } from './agent-api'
import { RDPSection } from './rdp-ui'
import { MarkdownContent } from './markdown'
import { acceptedChatImages, maxChatImages, prepareChatImage } from './chat-images'
import type { PendingImage } from './chat-images'
import { TerminalModal, terminalShellNames } from './terminal-modal'
import type { TerminalShell } from './terminal-modal'
import { useDraftsStore } from './state/drafts'
import type { DraftAttachment } from './state/drafts'
import { PinChips } from './components/pin-ui/Chips'
import { PromptComposer } from './components/pin-ui/PromptComposer'
import { PinTaskCard } from './components/pin-ui/TaskCard'
import type { PinTaskTone } from './components/pin-ui/models'

const timeFormat = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
const stateText: Record<TaskCard['state'], string> = {
  queued: '排队中', dispatched: '待接收', running: '执行中', paused: '已暂停', waiting_user: '等待用户',
  cancelling: '终止中', succeeded: '已完成', cancelled: '已取消', expired: '已过期', failed: '失败', unknown: '待核实',
}
const stepText: Record<string, string> = {
  running: '开始', waiting_user: '待确认', succeeded: '完成', failed: '失败', cancelled: '已取消', expired: '已过期',
  queued: '排队中', returning: '等待回传', unknown: '待核实',
}
const pendingToolStates = new Set(['queued', 'running', 'returning'])
const taskErrors: Record<string, string> = {
  E_DESKTOP_LOCKED: '请登录或解锁 Windows 桌面后重新截图。',
  E_HELPER_UNAVAILABLE: 'Windows 执行器暂时不可用。',
  E_UPLOAD: '截图上传失败。',
  E_CAP_UNSUPPORTED: '设备不支持此项任务。',
  E_BUSY: 'Windows 执行器正在处理另一项截图。',
  E_TIMEOUT: '等待设备操作超时。',
  E_INTERNAL: '任务执行时发生错误。',
}
const commandIcons = { 'device.battery': Zap, 'device.info': Info, 'screen.capture': Camera }
type PendingAttachment = DraftAttachment

export function Conversation({ device, devices, commands, session, opened, back, onOpenDetails, onOpenProbe, onOpenMusic, onOpenTerminal }: {
  device: Device
  devices: Device[]
  commands: Command[]
  session: Session
  opened: boolean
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
  const isMusicCapable = (isWindowsDevice || isAndroidDevice) && !device.revoked
  const isProbeCapable = !isFreeChat && !device.is_demo && !device.revoked && !isSSHDevice
  const terminalOnline = device.conn_state === 'online' || device.conn_state === 'unstable'
  const [activeTerminal, setActiveTerminal] = useState<TerminalShell | null>(null)
  const [details, setDetails] = useState(false)
  const [confirmClear, setConfirmClear] = useState(false)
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
    `最近输入 ${metrics.session_tokens.toLocaleString()} Tokens`,
    `最近缓存命中 ${metrics.cached_tokens.toLocaleString()} Tokens`,
    `累计缓存命中率 ${(metrics.cache_hit_rate * 100).toFixed(1)}%`,
    `已压缩 ${metrics.compaction_count} 次`,
  ].join(' · ')
  const physicalDevices = useMemo(() => devices.filter(d => !d.is_demo && !d.revoked && d.id !== FREE_CHAT_ID), [devices])
  const mentionTokens = useMemo(() => deviceMentionTokens(physicalDevices), [physicalDevices])
  const mention = mentionCursor === null || mentionDismissed ? null : detectMentionQuery(draft, mentionCursor)
  const mentionQuery = mention?.query.toLowerCase() ?? ''
  const mentionOptions = mention ? physicalDevices.filter(d => d.id !== device.id &&
    [d.name, d.group, d.os_version, d.id].some(field => field.toLowerCase().includes(mentionQuery)))
      .sort((a, b) => Number(b.conn_state === 'online') - Number(a.conn_state === 'online')) : []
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

  const sshConnection = useMutation({
    mutationFn: (disconnect: boolean) => disconnect
      ? agentAPI.disconnectSSH(device.id, session.csrf_token)
      : agentAPI.reconnectSSH(device.id, session.csrf_token),
    onSettled: () => Promise.all([
      client.invalidateQueries({ queryKey: devicesKey }),
      client.invalidateQueries({ queryKey: sshKey(device.id) }),
    ]),
  })

  const clear = useMutation({
    mutationFn: () => api.clearMessages(device.id, session.csrf_token),
    onSuccess: async () => {
      setConfirmClear(false)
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
      void client.invalidateQueries({ queryKey: key })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })

  const removeDevice = useMutation({
    mutationFn: () => agentAPI.deleteDevice(device.id, session.csrf_token),
    onSuccess: () => {
      setDetails(false)
      client.removeQueries({ queryKey: key })
      client.removeQueries({ queryKey: connectionKey(device.id) })
      void client.invalidateQueries({ queryKey: devicesKey })
      back()
    },
  })

  useEffect(() => {
    const node = composerRef.current
    if (!node) return
    node.style.height = 'auto'
    node.style.height = Math.min(node.scrollHeight, 160) + 'px'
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
      setImageError('快捷指令不支持携带图片，请直接发送文字指令或移除图片。')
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
      setImageError('正在处理图片，请稍后再添加。')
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
          errors.add('单条消息最多上传 4 张图片。')
          break
        }
        try {
          added.push(await prepareChatImage(file))
        } catch (error) {
          errors.add(error instanceof Error ? error.message : '无法读取这张图片。')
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

  return (
    <>
      <header className="chat-header">
        <button className="icon-button mobile-back" type="button" aria-label="返回设备列表" onClick={back}><ArrowLeft size={21} /></button>
        <DeviceIcon device={device} />
        <div className="chat-title">
          <div><h1 title={sessionTitle}>{device.name}</h1>{device.is_demo && <span className="demo-label">模拟设备</span>}</div>
          {isFreeChat ? <p className="chat-model" title={device.os_version}>直连大模型 · {device.os_version}</p>
            : <p><Connection state={device.conn_state} /><span className="title-divider" />{desktops[device.desktop_state]}</p>}
        </div>
        <div className="chat-header-actions">
          {device.task_state === 'running' && <span className="active-task"><LoaderCircle size={14} className="spin" /> {isFreeChat ? '思考中' : '执行中'}</span>}
          {isSSHDevice && (
            <button type="button" className="terminal-launch-button" disabled={sshConnection.isPending || device.revoked}
              title={terminalOnline ? '断开 SSH 连接' : '连接 SSH 设备'}
              onClick={() => sshConnection.mutate(terminalOnline)}>
              {sshConnection.isPending ? <LoaderCircle size={13} className="spin" aria-hidden="true" />
                : terminalOnline ? <PlugZap size={13} aria-hidden="true" /> : <Plug size={13} aria-hidden="true" />}
              <span>{sshConnection.isPending ? (sshConnection.variables ? '正在断开…' : '正在连接…') : (terminalOnline ? '断开' : '连接')}</span>
            </button>
          )}
          {isWindowsDevice && (['cmd', 'powershell'] as const).map(shell => (
            <button
              key={shell}
              type="button"
              className="terminal-launch-button"
              disabled={!terminalOnline}
              title={terminalOnline ? `打开远程 ${terminalShellNames[shell]} 终端` : `设备离线，无法打开 ${terminalShellNames[shell]} 终端`}
              onClick={() => onOpenTerminal ? onOpenTerminal(shell) : setActiveTerminal(shell)}
            >
              <Terminal size={13} aria-hidden="true" />
              <span>{terminalShellNames[shell]}</span>
            </button>
          ))}
          {(isLinuxDevice || isAndroidDevice) && (
            <button
              type="button"
              className="terminal-launch-button"
              disabled={!terminalOnline}
              title={terminalOnline ? isAndroidDevice ? '打开 Android Root Shell' : '打开远程 Shell 终端' : '设备离线，无法打开 Shell 终端'}
              onClick={() => onOpenTerminal ? onOpenTerminal('sh') : setActiveTerminal('sh')}
            >
              <Terminal size={13} aria-hidden="true" />
              <span>Shell</span>
            </button>
          )}
          {isProbeCapable && onOpenProbe && (
            <button
              type="button"
              className="terminal-launch-button"
              title="查看该设备的网络探针"
              onClick={onOpenProbe}
            >
              <Activity size={13} aria-hidden="true" />
              <span>探针</span>
            </button>
          )}
          {isMusicCapable && onOpenMusic && (
            <button
              type="button"
              className="terminal-launch-button"
              title="在该设备搜索、播放或下载音乐"
              onClick={onOpenMusic}
            >
              <Music2 size={13} aria-hidden="true" />
              <span>音乐</span>
            </button>
          )}
          {isAgentAICapable && device.platform !== 'android' && !device.revoked && (
            <button
              type="button"
              className={'policy-toggle' + (device.auto_approve ? ' is-auto' : '')}
              disabled={policy.isPending}
              title={device.auto_approve
                ? '已开启免确认：Agent 所有操作默认直接放行，点击可切换为需确认'
                : '当前敏感操作需手动确认，点击可开启免确认全自动执行'}
              onClick={() => policy.mutate(!device.auto_approve)}
            >
              {device.auto_approve ? <Zap size={13} /> : <Shield size={13} />}
              <span>{device.auto_approve ? '免确认' : '需确认'}</span>
            </button>
          )}
          {!isFreeChat && <Battery device={device} />}
          <button
            type="button"
            className="header-clear-button"
            title="清空聊天记录和图片，删除大模型会话"
            aria-label="清空记录"
            disabled={clear.isPending}
            onClick={() => { clear.reset(); setConfirmClear(true) }}
          >
            <Trash2 size={14} />
            <span>清空记录</span>
          </button>
          {!isFreeChat && <button type="button" className="icon-button" title="设备详情" aria-label="设备详情" onClick={() => onOpenDetails ? onOpenDetails() : setDetails(true)}><Info size={19} /></button>}
        </div>
      </header>
      {confirmClear && (
        <div className="inline-confirm-bar" role="region" aria-label="确认清空聊天记录">
          <span>确定清空「{device.name}」的所有聊天记录、附件和大模型会话吗？清空后无法恢复。</span>
          {clear.isError && <span className="inline-error" role="alert"><CircleAlert size={14} />{errorText(clear.error)}</span>}
          <div className="agent-actions">
            <button type="button" className="secondary-button" disabled={clear.isPending} onClick={() => setConfirmClear(false)}>取消</button>
            <button type="button" className="danger-button" disabled={clear.isPending || (isFreeChat && (send.isPending || preparing))} onClick={() => clear.mutate()}>
              {clear.isPending ? <><LoaderCircle size={14} className="spin" /> 正在清空…</> : <><Trash2 size={14} /> 确认清空</>}
            </button>
          </div>
        </div>
      )}
      {isSSHDevice && sshConnection.isError && <p className="inline-error ssh-connection-error" role="alert"><CircleAlert size={15} />{errorText(sshConnection.error)}</p>}
      <div
        className="conversation-scroll"
        ref={scroller}
        onScroll={event => {
          const node = event.currentTarget
          pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 56
          setStoredScrollTop(device.id, node.scrollTop)
        }}
      >
        <div className="message-list" aria-label="对话记录">
          {history.hasNextPage && (
            <button type="button" className="secondary-button older-button" onClick={loadOlder} disabled={history.isFetchingNextPage}>
              <ArrowUp size={15} />{history.isFetchingNextPage ? '加载中' : '加载更早消息'}
            </button>
          )}
          {history.isPending && <p className="message-notice" role="status"><LoaderCircle size={16} className="spin" /> 正在加载对话</p>}
          {history.isError && <p className="message-notice" role="alert">{errorText(history.error)} <button className="text-button" onClick={() => void history.refetch()}>重试</button></p>}
          {history.isSuccess && messages.length === 0 && <p className="message-notice">还没有消息。</p>}
          {messages.map(message => <MessageItem key={message.id} message={message} device={device} session={session} mentionTokens={mentionTokens} />)}
        </div>
      </div>
      <PromptComposer
        onSubmit={submitForm}
        badgeLabel={isFreeChat ? `直连 · ${device.os_version || '大模型'}` : `${device.name} · ${device.platform}`}
        canSend={Boolean(draft.trim() || pendingImages.length > 0) && !clear.isPending && !preparing}
        sending={send.isPending}
        dragging={dragging}
        onDragOver={dragImages}
        onDragLeave={event => {
          if (!(event.relatedTarget instanceof Node) || !event.currentTarget.contains(event.relatedTarget)) setDragging(false)
        }}
        onDrop={dropImages}
        quickCommandsSlot={availableCommands.length > 0 ? (
          <PinChips
            compact
            ariaLabel="快捷指令"
            value={null}
            onSelect={slash => submit(slash)}
            items={availableCommands.map(command => {
              const Icon = commandIcons[command.capability]
              return {
                id: command.slash,
                label: command.title,
                icon: <Icon size={14} aria-hidden="true" />,
                disabled: send.isPending || preparing,
              }
            })}
          />
        ) : undefined}
        errorSlot={(imageError || send.isError) ? (
          <p className="inline-error" role="alert">{imageError || errorText(send.error)}</p>
        ) : undefined}
        popoverSlot={(
          <>
            {activeMention && (
              <div className="mention-menu">
                <div className="mention-heading">引用设备</div>
                <div id={mentionListID} className="mention-options" role="listbox" aria-label="引用设备">
                  {mentionOptions.map((target, index) => (
                    <button
                      key={target.id} id={`${mentionListID}-${index}`} type="button" role="option" tabIndex={-1}
                      ref={index === activeMentionIndex ? activeMentionRef : undefined}
                      aria-selected={index === activeMentionIndex}
                      onPointerDown={event => event.preventDefault()}
                      onClick={() => completeMention(target)}
                    >
                      <DeviceIcon device={target} />
                      <span className="mention-device">
                        <strong title={target.name}>{target.name}</strong>
                        {(target.group || mentionTokens.get(target.name)?.id !== target.id) &&
                          <small>{[target.group, mentionTokens.get(target.name)?.id !== target.id && target.id].filter(Boolean).join(' · ')}</small>}
                      </span>
                      <Connection state={target.conn_state} />
                    </button>
                  ))}
                </div>
              </div>
            )}
            {suggestions.length > 0 && (
              <ul className="slash-menu" aria-label="可用指令">
                {suggestions.map(command => (
                  <li key={command.slash}>
                    <button type="button" onClick={() => submit(command.slash)} disabled={send.isPending || preparing}>
                      <Terminal size={16} /><span>{command.title}</span><code>{command.slash}</code>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </>
        )}
        attachmentsSlot={pendingImages.length > 0 ? (
          <div className="composer-attachments" aria-label="待发送图片">
            {pendingImages.map(image => (
              <div className="composer-thumb" key={image.id}>
                <button type="button" className="composer-thumb-preview" onClick={() => setImagePreview(image)} aria-label={'预览 ' + image.file.name}>
                  <img src={image.preview} alt={image.file.name} />
                </button>
                <button
                  type="button" className="composer-thumb-remove" disabled={send.isPending} aria-label={'移除 ' + image.file.name}
                  onClick={() => { removeStoredImage(device.id, image.id); setImageError('') }}
                ><X size={13} /></button>
              </div>
            ))}
          </div>
        ) : undefined}
        inputSlot={(
          <textarea
            ref={composerRef}
            aria-label="消息内容" rows={2} maxLength={2000} value={draft}
            aria-controls={activeMention ? mentionListID : undefined}
            aria-activedescendant={activeMention ? `${mentionListID}-${activeMentionIndex}` : undefined}
            placeholder={isFreeChat ? '输入消息，键入 @ 引用设备' : '描述设备任务，键入 @ 引用设备或 / 查看指令'}
            onChange={event => { setDraft(event.target.value); dismissSlash(false); updateMention(event.currentTarget, true); setImageError('') }}
            onSelect={event => updateMention(event.currentTarget)}
            onFocus={event => updateMention(event.currentTarget)}
            onBlur={() => setMentionCursor(null)}
            onKeyDown={composerKey}
            onPaste={pasteImages}
          />
        )}
        leadingToolsSlot={(
          <>
            <input
              ref={fileInputRef} type="file" accept={acceptedChatImages} multiple hidden
              onChange={event => {
                const files = Array.from(event.currentTarget.files ?? [])
                event.currentTarget.value = ''
                void addImages(files)
              }}
            />
            <button
              type="button" className="icon-button attach-button" disabled={send.isPending || clear.isPending || preparing}
              title="添加图片（也支持直接 Ctrl+V 粘贴）" aria-label="添加图片" onClick={() => fileInputRef.current?.click()}
            >
              {preparing ? <LoaderCircle size={17} className="spin" /> : <Plus size={18} />}
            </button>
          </>
        )}
      />
      {imagePreview && <ImagePreview src={imagePreview.preview} name={imagePreview.file.name} close={() => setImagePreview(null)} />}
      {!isFreeChat && !onOpenDetails && details && <Details
        key={device.id}
        device={device}
        csrf={session.csrf_token}
        close={() => { if (!removeDevice.isPending) { removeDevice.reset(); setDetails(false) } }}
        onToggleAutoApprove={!device.is_demo && (device.platform === 'windows' || device.platform === 'linux') ? enabled => policy.mutate(enabled) : undefined}
        policyPending={policy.isPending}
        onDelete={() => removeDevice.mutate()}
        deletePending={removeDevice.isPending}
        deleteError={removeDevice.isError ? errorText(removeDevice.error) : undefined}
      >
        {!device.is_demo && device.platform === 'windows' && <BrowserExtensionSection device={device} session={session} />}
        {!device.is_demo && device.platform === 'windows' && <RDPSection device={device} session={session} />}
        {!device.is_demo && device.ssh_managed && <SSHSection device={device} devices={devices} session={session} />}
        {!device.is_demo && !device.ssh_managed && <DeviceOperations device={device} session={session} />}
      </Details>}
      {activeTerminal && <TerminalModal
        deviceID={device.id}
        deviceName={device.name}
        shell={activeTerminal}
        onClose={() => setActiveTerminal(null)}
      />}
    </>
  )
}

function CopyMessageButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)
  async function copy() {
    try {
      await navigator.clipboard.writeText(text)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1600)
    } catch {
      // Ignore clipboard permission errors in restricted contexts.
    }
  }
  return (
    <button type="button" className="copy-message-button" onClick={() => void copy()} aria-label="复制消息内容" title="复制 Markdown 原文">
      {copied ? <><Check size={12} /> 已复制</> : <><Copy size={12} /> 复制</>}
    </button>
  )
}

function MessageItem({ message, device, session, mentionTokens }: {
  message: Message; device: Device; session: Session; mentionTokens: ReadonlyMap<string, Device | null>
}) {
  const time = timeFormat.format(message.created_at)
  if (message.type === 'system') {
    return <p className="system-message"><time>{time}</time><span>{message.text}</span></p>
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
      <div className="text-message agent">
        <div className="markdown-body">
          <MarkdownContent text={message.text} />
        </div>
        <div className="message-meta">
          <time>{time}</time>
          <CopyMessageButton text={message.text} />
        </div>
      </div>
    )
  }
  return (
    <div className={'text-message ' + message.sender}>
      <p className="plain-text">{text}</p><time>{time}</time>
    </div>
  )
}

function UserImageMessage({ text, time, images }: { text: ReactNode; time: string; images: MediaCard[] }) {
  const [previewID, setPreviewID] = useState<string | null>(null)
  const selected = images.find(image => image.id === previewID)
  const full = selected ? api.attachment(selected.id, 'content') : ''
  return (
    <div className="text-message user">
      <div className="user-media-bubble">
        {text && <p>{text}</p>}
        {images.length > 0 ? (
          <div className="user-message-images" aria-label="消息图片">
            {images.map(image => (
              <button type="button" key={image.id} aria-label={'预览 ' + image.name} onClick={() => setPreviewID(image.id)}>
                <img src={api.attachment(image.id, 'thumb')} alt={image.name} loading="lazy" />
              </button>
            ))}
          </div>
        ) : !text && <span className="expired-image">图片已过期</span>}
      </div>
      <time>{time}</time>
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
    queueText = '等待设备接入聊天任务'
  }
  const remoteSteps = card.timeline.filter(event => event.step_key === 'remote_tool')
  const runningRemoteSteps = remoteSteps.filter(event => event.status === 'running')
  const toolSteps = card.timeline.filter(event => event.step_key.startsWith('tool:'))
  const activeTool = toolSteps.find(event => pendingToolStates.has(event.status))
  const needsReview = toolSteps.some(event => event.status === 'unknown')
  const canRetry = card.source !== 'chat' && !needsReview && (card.state === 'failed' || card.state === 'expired')
  const showLocalSteps = remoteSteps.length === 0 || card.timeline.some(event => event.attempt > 0)
  // AI 的后续调用数由模型动态决定，保留最后一步给任务总结。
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
  const pendingText = { pause: '正在暂停', resume: '正在继续', cancel: '终止中', force: '强制终止中' }
  const error = card.error_code && card.state === 'failed' ? taskErrors[card.error_code] ?? card.error_code : null
  const statusTone: PinTaskTone =
    card.state === 'succeeded' ? 'green'
      : card.state === 'failed' ? 'red'
      : card.state === 'running' ? 'violet'
      : ['queued', 'paused', 'waiting_user', 'cancelling', 'expired', 'unknown'].includes(card.state) ? 'amber'
      : 'gray'
  const hasActions = (controllable && !card.control && (card.state === 'running' || card.state === 'paused'))
    || canCancel || (device.is_demo && card.state === 'queued')
    || awaitingForce || canRetry

  return (
    <PinTaskCard
      title={card.title}
      subtitle={device.is_demo ? '模拟任务' : undefined}
      statusLabel={card.control ? pendingText[card.control] : stateText[card.state]}
      statusTone={statusTone}
      stepDone={stepIndex}
      stepTotal={stepTotal}
      progressNote={subtitle || undefined}
      elapsedText={elapsed !== null ? `${elapsed.toFixed(1)} s` : null}
      defaultStepsOpen={remoteSteps.length > 0 || needsReview || toolSteps.some(event => event.status === 'failed')}
      steps={card.timeline.map(event => {
        const tool = event.step_key.startsWith('tool:')
        const pending = tool && pendingToolStates.has(event.status)
        const duration = pending ? Math.max(event.elapsed_ms, (card.finished_at ?? now) - event.created_at) : event.elapsed_ms
        const label = tool
          ? [event.step_name, event.status === 'failed' && '失败', event.detail || stepText[event.status]]
          : [event.step_name, event.detail !== event.step_name && event.detail, event.step_name && stepText[event.status]]
        return {
          key: event.seq,
          label: label.filter(Boolean).join(' · '),
          done: event.status === 'succeeded',
          meta: tool || ((event.attempt > 0 || event.step_key === 'remote_tool') && event.status !== 'running')
            ? (duration / 1000).toFixed(2) + ' s'
            : timeFormat.format(event.created_at),
        }
      })}
      actions={hasActions ? (
        <div className="task-controls">
          {controllable && !card.control && card.state === 'running' &&
            <button className="text-button" type="button" disabled={control.isPending} onClick={() => control.mutate('pause')}>暂停</button>}
          {controllable && !card.control && card.state === 'paused' &&
            <button className="text-button" type="button" disabled={control.isPending} onClick={() => control.mutate('resume')}>继续</button>}
          {(canCancel || (device.is_demo && card.state === 'queued')) &&
            <button className="text-button" type="button" disabled={control.isPending} onClick={() => control.mutate('cancel')}>{card.state === 'queued' ? '撤回' : '终止'}</button>}
          {awaitingForce &&
            <button className="text-button task-force" type="button" disabled={control.isPending} onClick={() => control.mutate('force')}>强制终止</button>}
          {canRetry &&
            <button className="text-button" type="button" disabled={control.isPending} onClick={() => control.mutate('retry')}>重试</button>}
        </div>
      ) : undefined}
      alerts={(card.stalled || control.isError || error) ? (
        <>
          {card.stalled && <p className="inline-error" role="status"><CircleAlert size={15} />疑似卡住，暂未收到任务心跳。</p>}
          {(control.isError || error) && <p className="inline-error" role="alert"><CircleAlert size={15} />{control.isError ? errorText(control.error) : error}</p>}
        </>
      ) : undefined}
    />
  )
}

function StatusMessage({ card }: { card: StatusCard }) {
  const android = card.android
  const memory = android?.memory ?? card.memory
  const size = (bytes: number) => (bytes / (1024 ** 3)).toFixed(1) + ' GiB'
  return (
    <article className="message-card status-card">
      <header className="card-header">
        <span className="card-icon status-icon">{card.battery_pct === null ? <Info size={18} /> : <BatteryCharging size={18} />}</span>
        <div><h2>{card.title}</h2></div>
      </header>
      <dl>
        <div><dt>电量</dt><dd>{card.battery_pct === null ? '不适用' : card.battery_pct + '%'}</dd></div>
        {card.charging !== null && <div><dt>充电状态</dt><dd>{card.charging ? '充电中' : '未充电'}</dd></div>}
        <div><dt>系统</dt><dd>{card.os_version} · {card.arch}</dd></div>
        <div><dt>{android ? '屏幕' : '桌面'}</dt><dd>{desktops[card.desktop_state]}</dd></div>
        {memory && <div><dt>可用内存</dt><dd>{size(memory.available_bytes)} / {size(memory.total_bytes)}</dd></div>}
        {android && <>
          <div><dt>Root</dt><dd>{android.root_manager}</dd></div>
          <div><dt>无障碍执行器</dt><dd>{helpers[android.helper_state]}</dd></div>
          {android.battery_temp_c !== undefined && <div><dt>电池温度</dt><dd>{android.battery_temp_c.toFixed(1)} °C</dd></div>}
          <div><dt>CPU</dt><dd>{android.logical_cpu_count} 核{android.cpu_pct !== undefined ? ' · ' + android.cpu_pct.toFixed(1) + '%' : ''}</dd></div>
          {android.disks?.map(disk => <div key={disk.drive}><dt>{disk.drive}</dt><dd>{size(disk.free_bytes)} / {size(disk.total_bytes)}</dd></div>)}
          {!!android.local_ips?.length && <div><dt>本机地址</dt><dd>{android.local_ips.join('、')}</dd></div>}
        </>}
      </dl>
    </article>
  )
}

function ScreenshotMessage({ card }: { card: MediaCard }) {
  const [preview, setPreview] = useState(false)
  const full = api.attachment(card.id, 'content')
  return (
    <article className="message-card media-card">
      <button type="button" className="media-thumbnail" aria-label="预览截图" onClick={() => setPreview(true)}>
        <img src={api.attachment(card.id, 'thumb')} alt="主显示器截图" loading="lazy" />
      </button>
      <footer>
        <span>{card.device_name ? `[${card.device_name}] ` : ''}截图 · {Math.max(1, Math.round(card.size / 1024))} KB</span>
        <a className="text-button" href={full + '?download=1'} download={card.name}><Download size={14} />下载</a>
      </footer>
      {preview && <ImagePreview src={full} name={card.name} title="截图预览" download={full + '?download=1'} close={() => setPreview(false)} />}
    </article>
  )
}

function ImagePreview({ src, name, title = '图片预览', download, close }: {
  src: string
  name: string
  title?: string
  download?: string
  close: () => void
}) {
  const [zoomed, setZoomed] = useState(false)
  return (
    <Panel title={title} className="media-preview" close={close}>
      <div className={'media-preview-image' + (zoomed ? ' zoomed' : '')}>
        <img src={src} alt={name} />
      </div>
      <footer>
        <button type="button" className="text-button" onClick={() => setZoomed(value => !value)}>{zoomed ? '适应窗口' : '放大'}</button>
        {download && <a className="text-button" href={download} download={name}><Download size={14} />下载原图</a>}
      </footer>
    </Panel>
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
  const title = card.device_name ? `[${card.device_name}] 请审核这一次操作` : '操作确认'
  return (
    <article className="message-card confirmation-card" aria-label={title}>
      <header className="card-header">
        <span className="card-icon"><CircleAlert size={18} /></span>
        <div><h2>{title}</h2></div>
        <span className={'task-state ' + (card.decision === 'pending' ? 'waiting_user' : '')} role="status">{status}</span>
      </header>
      {crossDevice && <p>目标设备编号 <code>{card.target_device_id}</code></p>}
      <p>{card.summary}</p>
      {card.attachment_id && (
        <a className="confirmation-image" href={api.attachment(card.attachment_id, 'content')} target="_blank" rel="noreferrer">
          <img src={api.attachment(card.attachment_id, 'thumb')} alt="待确认操作的截图" loading="lazy" />
        </a>
      )}
      {card.decision === 'pending' && (
        <footer>
          <button type="button" className="secondary-button" disabled={busy} onClick={() => decision.mutate(false)}>拒绝</button>
          {!crossDevice && !card.device_name && device.id !== FREE_CHAT_ID && device.platform !== 'android' && !device.revoked &&
            <button type="button" className="secondary-button" disabled={busy} onClick={() => approveAll.mutate()}>确认并开启本机免确认</button>}
          <button type="button" className="primary-button" disabled={busy} onClick={() => decision.mutate(true)}>确认执行</button>
        </footer>
      )}
      {(decision.isError || approveAll.isError) && (
        <p className="inline-error" role="alert">{errorText(decision.error ?? approveAll.error)}</p>
      )}
    </article>
  )
}
