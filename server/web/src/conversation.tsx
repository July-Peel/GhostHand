import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { ClipboardEvent, DragEvent, FormEvent, KeyboardEvent, ReactNode } from 'react'
import { useInfiniteQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import {
  Accordion,
  ActionIcon,
  Alert,
  Anchor,
  Badge,
  Box,
  Button,
  Card,
  Center,
  Code,
  CopyButton,
  FileButton,
  Group,
  Image,
  Loader,
  Modal,
  Paper,
  Progress,
  SimpleGrid,
  Stack,
  Text,
  Textarea,
  Timeline,
  Tooltip,
  UnstyledButton,
} from '@mantine/core'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import {
  ArrowUp,
  BatteryCharging,
  Camera,
  Check,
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

export function Conversation({
  device,
  devices,
  commands,
  session,
  opened,
}: {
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
  const scroller = useRef<HTMLDivElement>(null)
  const composerRef = useRef<HTMLTextAreaElement>(null)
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

  function openClearConfirm() {
    modals.openConfirmModal({
      title: `清空「${device.name}」对话`,
      children: <Text size="sm">将清除所有聊天记录、附件与当前模型上下文，无法恢复。</Text>,
      labels: { confirm: '确认清空', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => clear.mutate(),
    })
  }

  const canSend = Boolean(draft.trim() || pendingImages.length > 0) && !clear.isPending && !preparing

  return (
    <Box style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}>
      <Group
        px="md"
        py="xs"
        justify="space-between"
        wrap="nowrap"
        gap="sm"
        style={{ borderBottom: '1px solid var(--mantine-color-default-border)', flexShrink: 0 }}
      >
        <Group gap="xs" wrap="nowrap" miw={0}>
          <DeviceIcon device={device} size="sm" />
          <Text fw={600} size="sm" truncate title={sessionTitle || device.name}>{device.name}</Text>
          {isFreeChat ? (
            <Badge size="xs" variant="light" color="violet" visibleFrom="xs">{device.os_version}</Badge>
          ) : (
            <Connection state={device.conn_state} />
          )}
          {device.task_state === 'running' && (
            <Badge size="xs" color="indigo" leftSection={<Loader size={10} />}>
              {isFreeChat ? '思考中' : '执行中'}
            </Badge>
          )}
        </Group>

        <Group gap={6} wrap="nowrap" style={{ flexShrink: 0 }}>
          {isSSHDevice && (
            <Button
              size="compact-xs"
              variant={terminalOnline ? 'light' : 'default'}
              color={terminalOnline ? 'teal' : 'gray'}
              loading={sshConnection.isPending}
              disabled={device.revoked}
              leftSection={terminalOnline ? <PlugZap size={13} /> : <Plug size={13} />}
              onClick={() => sshConnection.mutate(canDisconnectSSH ? 'disconnect' : 'connect')}
            >
              {canDisconnectSSH ? '断开' : '连接'}
            </Button>
          )}

          {isAgentAICapable && !device.revoked && (
            <Tooltip label={device.auto_approve ? '免确认执行（点击切换）' : '敏感操作需确认（点击切换）'}>
              <Button
                size="compact-xs"
                variant={device.auto_approve ? 'light' : 'default'}
                color={device.auto_approve ? 'orange' : 'gray'}
                disabled={policy.isPending}
                leftSection={device.auto_approve ? <Zap size={12} /> : <Shield size={12} />}
                onClick={() => policy.mutate(!device.auto_approve)}
              >
                {device.auto_approve ? '免确认' : '需确认'}
              </Button>
            </Tooltip>
          )}

          {!isFreeChat && <Box visibleFrom="sm"><Battery device={device} /></Box>}

          <Tooltip label="清空记录">
            <ActionIcon
              variant="subtle"
              color="gray"
              size="sm"
              aria-label="清空记录"
              disabled={clear.isPending}
              onClick={openClearConfirm}
            >
              <Trash2 size={15} />
            </ActionIcon>
          </Tooltip>
        </Group>
      </Group>

      {isSSHDevice && !device.revoked && (
        <Box px="md" pt="xs" style={{ flexShrink: 0 }}>
          <SSHFeedback connection={ssh} busy={sshConnection.isPending} />
        </Box>
      )}

      <Box
        ref={scroller}
        flex={1}
        style={{ minHeight: 0, overflowY: 'auto' }}
        onScroll={event => {
          const node = event.currentTarget
          pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 56
          setStoredScrollTop(device.id, node.scrollTop)
        }}
      >
        <Stack maw={840} mx="auto" p={{ base: 'sm', sm: 'md' }} gap="sm" aria-label="对话记录">
          {history.hasNextPage && (
            <Center>
              <Button variant="subtle" size="xs" leftSection={<ArrowUp size={13} />} loading={history.isFetchingNextPage} onClick={loadOlder}>
                加载更早消息
              </Button>
            </Center>
          )}

          {history.isPending && (
            <Center py="xl"><Loader size="sm" /></Center>
          )}

          {history.isError && (
            <Center py="xl">
              <Stack align="center" gap="xs">
                <Text size="sm" c="red">{errorText(history.error)}</Text>
                <Button size="xs" variant="default" onClick={() => void history.refetch()}>重试</Button>
              </Stack>
            </Center>
          )}

          {history.isSuccess && messages.length === 0 && (
            <Center py="xl">
              <Text size="sm" c="dimmed">发送消息开始对话</Text>
            </Center>
          )}

          {messages.map(message => (
            <MessageItem key={message.id} message={message} device={device} session={session} mentionTokens={mentionTokens} />
          ))}
        </Stack>
      </Box>

      <Box
        className="gh-safe-bottom"
        px={{ base: 'xs', sm: 'md' }}
        py="xs"
        style={{ borderTop: '1px solid var(--mantine-color-default-border)', flexShrink: 0 }}
        onDragOver={dragImages}
        onDragLeave={event => {
          if (!(event.relatedTarget instanceof Node) || !event.currentTarget.contains(event.relatedTarget)) setDragging(false)
        }}
        onDrop={dropImages}
      >
        <Box maw={840} mx="auto" pos="relative">
          {(activeMention || suggestions.length > 0) && (
            <Paper
              withBorder
              shadow="md"
              p={4}
              radius="md"
              mb="xs"
              style={{
                position: 'absolute',
                bottom: '100%',
                left: 0,
                right: 0,
                maxHeight: 220,
                overflowY: 'auto',
                zIndex: 20,
              }}
            >
              {activeMention && (
                <Stack id={mentionListID} gap={2} role="listbox" aria-label="引用设备">
                  {mentionOptions.map((target, index) => (
                    <UnstyledButton
                      key={target.id}
                      id={`${mentionListID}-${index}`}
                      role="option"
                      tabIndex={-1}
                      ref={index === activeMentionIndex ? activeMentionRef : undefined}
                      aria-selected={index === activeMentionIndex}
                      onPointerDown={e => e.preventDefault()}
                      onClick={() => completeMention(target)}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        padding: '6px 8px',
                        borderRadius: 'var(--mantine-radius-sm)',
                        background: index === activeMentionIndex ? 'var(--mantine-color-indigo-light)' : undefined,
                      }}
                    >
                      <Group gap="xs" wrap="nowrap" miw={0}>
                        <DeviceIcon device={target} size="sm" />
                        <Text size="sm" fw={500} truncate>{target.name}</Text>
                        {target.group && <Text size="xs" c="dimmed">{target.group}</Text>}
                      </Group>
                      <Connection state={target.conn_state} />
                    </UnstyledButton>
                  ))}
                </Stack>
              )}

              {suggestions.length > 0 && (
                <Stack gap={2}>
                  {suggestions.map(command => (
                    <UnstyledButton
                      key={command.slash}
                      disabled={send.isPending || preparing}
                      onClick={() => submit(command.slash)}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        padding: '6px 8px',
                        borderRadius: 'var(--mantine-radius-sm)',
                      }}
                    >
                      <Group gap="xs">
                        <Terminal size={14} />
                        <Text size="sm">{command.title}</Text>
                      </Group>
                      <Code fz="xs">{command.slash}</Code>
                    </UnstyledButton>
                  ))}
                </Stack>
              )}
            </Paper>
          )}

          <Stack gap={6}>
            {availableCommands.length > 0 && (
              <Group gap={6} wrap="nowrap" style={{ overflowX: 'auto' }}>
                {availableCommands.map(command => {
                  const Icon = commandIcons[command.capability]
                  return (
                    <Button
                      key={command.slash}
                      size="compact-xs"
                      variant="default"
                      radius="xl"
                      leftSection={<Icon size={12} />}
                      disabled={send.isPending || preparing}
                      onClick={() => submit(command.slash)}
                      style={{ flexShrink: 0 }}
                    >
                      {command.title}
                    </Button>
                  )
                })}
              </Group>
            )}

            {(imageError || send.isError) && (
              <Text size="xs" c="red" role="alert">{imageError || errorText(send.error)}</Text>
            )}

            <form onSubmit={submitForm}>
              <Paper
                withBorder
                radius="lg"
                p="xs"
                style={{
                  borderColor: dragging ? 'var(--mantine-color-indigo-5)' : undefined,
                  background: dragging ? 'var(--mantine-color-indigo-light)' : undefined,
                }}
              >
                <Stack gap="xs">
                  {pendingImages.length > 0 && (
                    <Group gap="xs" wrap="wrap">
                      {pendingImages.map(image => (
                        <Box key={image.id} pos="relative">
                          <UnstyledButton onClick={() => setImagePreview(image)} aria-label={'预览 ' + image.file.name}>
                            <Image src={image.preview} alt={image.file.name} w={56} h={56} radius="sm" fit="cover" />
                          </UnstyledButton>
                          <ActionIcon
                            size={18}
                            radius="xl"
                            variant="filled"
                            color="dark"
                            pos="absolute"
                            top={-6}
                            right={-6}
                            disabled={send.isPending}
                            aria-label={'移除 ' + image.file.name}
                            onClick={() => { removeStoredImage(device.id, image.id); setImageError('') }}
                          >
                            <X size={11} />
                          </ActionIcon>
                        </Box>
                      ))}
                    </Group>
                  )}

                  <Group align="flex-end" gap="xs" wrap="nowrap">
                    <FileButton multiple accept={acceptedChatImages} onChange={files => void addImages(files)}>
                      {props => (
                        <Tooltip label="添加图片">
                          <ActionIcon
                            {...props}
                            variant="subtle"
                            color="gray"
                            size="lg"
                            radius="xl"
                            disabled={send.isPending || clear.isPending || preparing}
                            loading={preparing}
                            aria-label="添加图片"
                          >
                            <Plus size={18} />
                          </ActionIcon>
                        </Tooltip>
                      )}
                    </FileButton>

                    <Textarea
                      ref={composerRef}
                      flex={1}
                      variant="unstyled"
                      autosize
                      minRows={1}
                      maxRows={6}
                      maxLength={2000}
                      aria-label="消息内容"
                      aria-controls={activeMention ? mentionListID : undefined}
                      aria-activedescendant={activeMention ? `${mentionListID}-${activeMentionIndex}` : undefined}
                      placeholder={isFreeChat ? '输入消息，@ 引用设备' : '输入指令或任务，@ 引用设备，/ 快捷指令'}
                      value={draft}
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

                    <ActionIcon
                      type="submit"
                      variant="filled"
                      size="lg"
                      radius="xl"
                      loading={send.isPending}
                      disabled={!canSend}
                      aria-label="发送"
                    >
                      <Send size={16} />
                    </ActionIcon>
                  </Group>
                </Stack>
              </Paper>
            </form>
          </Stack>
        </Box>
      </Box>

      {imagePreview && (
        <ImagePreview src={imagePreview.preview} name={imagePreview.file.name} close={() => setImagePreview(null)} />
      )}
    </Box>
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
      <Center>
        <Text size="xs" c="dimmed" ta="center">
          {time} · {message.text}
        </Text>
      </Center>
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
      <Box maw={{ base: '96%', sm: '85%' }}>
        <Paper withBorder p="sm" radius="md">
          <MarkdownContent text={message.text} />
          <Group justify="space-between" mt={6} gap="xs">
            <Text size="xs" c="dimmed" className="tabular-nums">{time}</Text>
            <CopyButton value={message.text} timeout={1500}>
              {({ copied, copy }) => (
                <Tooltip label={copied ? '已复制' : '复制'}>
                  <ActionIcon variant="subtle" color={copied ? 'teal' : 'gray'} size="xs" onClick={copy} aria-label="复制消息">
                    {copied ? <Check size={12} /> : <Copy size={12} />}
                  </ActionIcon>
                </Tooltip>
              )}
            </CopyButton>
          </Group>
        </Paper>
      </Box>
    )
  }

  return (
    <Box ml="auto" maw={{ base: '90%', sm: '78%' }}>
      <Paper p="sm" radius="md" bg="indigo.6" c="white">
        <Text size="sm" style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{text}</Text>
        <Text size="10px" ta="right" mt={4} opacity={0.78} className="tabular-nums">{time}</Text>
      </Paper>
    </Box>
  )
}

function UserImageMessage({ text, time, images }: { text: ReactNode; time: string; images: MediaCard[] }) {
  const [previewID, setPreviewID] = useState<string | null>(null)
  const selected = images.find(image => image.id === previewID)
  const full = selected ? api.attachment(selected.id, 'content') : ''

  return (
    <Box ml="auto" maw={{ base: '90%', sm: '78%' }}>
      <Paper p="sm" radius="md" bg="indigo.6" c="white">
        <Stack gap="xs">
          {text && <Text size="sm" style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{text}</Text>}
          {images.length > 0 ? (
            <Group gap="xs" wrap="wrap">
              {images.map(image => (
                <UnstyledButton key={image.id} aria-label={'预览 ' + image.name} onClick={() => setPreviewID(image.id)}>
                  <Image src={api.attachment(image.id, 'thumb')} alt={image.name} w={84} h={84} radius="sm" fit="cover" />
                </UnstyledButton>
              ))}
            </Group>
          ) : !text && <Text size="xs" opacity={0.8}>图片已过期</Text>}
          <Text size="10px" ta="right" opacity={0.78} className="tabular-nums">{time}</Text>
        </Stack>
      </Paper>
      {selected && <ImagePreview src={full} name={selected.name} download={full + '?download=1'} close={() => setPreviewID(null)} />}
    </Box>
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

  const statusColor =
    card.state === 'succeeded' ? 'teal'
      : card.state === 'failed' ? 'red'
      : card.state === 'running' ? 'indigo'
      : ['queued', 'paused', 'waiting_user', 'cancelling', 'expired', 'unknown'].includes(card.state) ? 'yellow'
      : 'gray'

  const pct = stepTotal > 0 ? Math.min(100, Math.round((stepIndex / stepTotal) * 100)) : 0
  const hasActions = (controllable && !card.control && (card.state === 'running' || card.state === 'paused'))
    || canCancel || (device.is_demo && card.state === 'queued')
    || awaitingForce || canRetry
  const defaultOpen = remoteSteps.length > 0 || needsReview || toolSteps.some(event => event.status === 'failed')

  return (
    <Card padding="sm" maw={{ base: '100%', sm: '85%' }}>
      <Stack gap="xs">
        <Group justify="space-between" align="flex-start" wrap="wrap" gap="xs">
          <Group gap="xs" miw={0} flex={1}>
            <Text fw={600} size="sm" truncate>{card.title}</Text>
            {device.is_demo && <Badge size="xs" variant="outline" color="gray">模拟</Badge>}
          </Group>
          <Group gap="xs" style={{ flexShrink: 0 }}>
            {elapsed !== null && <Text size="xs" c="dimmed" className="tabular-nums">{elapsed.toFixed(1)}s</Text>}
            <Badge size="xs" color={statusColor}>{card.control ? pendingText[card.control] : stateText[card.state]}</Badge>
          </Group>
        </Group>

        {stepTotal > 0 && (
          <Stack gap={4}>
            <Progress value={pct} size="xs" color={statusColor} animated={card.state === 'running'} />
            {subtitle && <Text size="xs" c="dimmed" truncate>{subtitle}</Text>}
          </Stack>
        )}

        {card.stalled && (
          <Alert color="yellow" variant="light" py={6} icon={<CircleAlert size={14} />}>
            <Text size="xs">暂未收到任务心跳</Text>
          </Alert>
        )}

        {(control.isError || error) && (
          <Alert color="red" variant="light" py={6} icon={<CircleAlert size={14} />}>
            <Text size="xs">{control.isError ? errorText(control.error) : error}</Text>
          </Alert>
        )}

        {card.timeline.length > 0 && (
          <Accordion variant="filled" radius="sm" defaultValue={defaultOpen ? 'steps' : undefined}>
            <Accordion.Item value="steps">
              <Accordion.Control py={4}>
                <Text size="xs" fw={500}>执行步骤 ({card.timeline.length})</Text>
              </Accordion.Control>
              <Accordion.Panel>
                <Timeline active={card.timeline.length} bulletSize={14} lineWidth={2}>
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
                    const color = event.status === 'succeeded' ? 'teal' : event.status === 'failed' ? 'red' : 'indigo'
                    return (
                      <Timeline.Item key={event.seq} color={color}>
                        <Group justify="space-between" gap="xs" wrap="nowrap">
                          <Text size="xs" style={{ wordBreak: 'break-word' }}>{label.filter(Boolean).join(' · ')}</Text>
                          <Text size="10px" c="dimmed" className="tabular-nums" style={{ flexShrink: 0 }}>{meta}</Text>
                        </Group>
                      </Timeline.Item>
                    )
                  })}
                </Timeline>
              </Accordion.Panel>
            </Accordion.Item>
          </Accordion>
        )}

        {hasActions && (
          <Group gap="xs" justify="flex-end">
            {controllable && !card.control && card.state === 'running' && (
              <Button size="compact-xs" variant="default" disabled={control.isPending} onClick={() => control.mutate('pause')}>暂停</Button>
            )}
            {controllable && !card.control && card.state === 'paused' && (
              <Button size="compact-xs" variant="light" disabled={control.isPending} onClick={() => control.mutate('resume')}>继续</Button>
            )}
            {(canCancel || (device.is_demo && card.state === 'queued')) && (
              <Button size="compact-xs" variant="subtle" color="red" disabled={control.isPending} onClick={() => control.mutate('cancel')}>
                {card.state === 'queued' ? '撤回' : '终止'}
              </Button>
            )}
            {awaitingForce && (
              <Button size="compact-xs" variant="filled" color="red" disabled={control.isPending} onClick={() => control.mutate('force')}>
                强制终止
              </Button>
            )}
            {canRetry && (
              <Button size="compact-xs" variant="light" disabled={control.isPending} onClick={() => control.mutate('retry')}>重试</Button>
            )}
          </Group>
        )}
      </Stack>
    </Card>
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
    <Card padding="sm" maw={{ base: '100%', sm: '80%' }}>
      <Stack gap="xs">
        <Group gap="xs">
          {card.battery_pct === null ? <Info size={16} /> : <BatteryCharging size={16} />}
          <Text fw={600} size="sm">{card.title}</Text>
        </Group>
        <SimpleGrid cols={{ base: 1, sm: 2 }} spacing={6}>
          {rows.map(([k, v]) => (
            <Group key={k} gap={6} wrap="nowrap">
              <Text size="xs" c="dimmed" w={64} style={{ flexShrink: 0 }}>{k}</Text>
              <Text size="xs" truncate>{v}</Text>
            </Group>
          ))}
        </SimpleGrid>
      </Stack>
    </Card>
  )
}

function ScreenshotMessage({ card }: { card: MediaCard }) {
  const [preview, setPreview] = useState(false)
  const full = api.attachment(card.id, 'content')

  return (
    <Card padding="xs" maw={420}>
      <Stack gap={6}>
        <UnstyledButton aria-label="预览截图" onClick={() => setPreview(true)}>
          <Image src={api.attachment(card.id, 'thumb')} alt="屏幕截图" radius="sm" fit="contain" mah={260} />
        </UnstyledButton>
        <Group justify="space-between" px={4}>
          <Text size="xs" c="dimmed">
            {card.device_name ? `[${card.device_name}] ` : ''}{Math.max(1, Math.round(card.size / 1024))} KB
          </Text>
          <Anchor href={full + '?download=1'} download={card.name} size="xs">
            <Group gap={4}><Download size={13} />下载</Group>
          </Anchor>
        </Group>
      </Stack>
      {preview && <ImagePreview src={full} name={card.name} title="截图预览" download={full + '?download=1'} close={() => setPreview(false)} />}
    </Card>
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
    <Modal opened onClose={close} title={title} size="xl">
      <Stack gap="sm">
        <Image src={src} alt={name} fit="contain" mah="72vh" radius="sm" />
        {download && (
          <Group justify="flex-end">
            <Button component="a" href={download} download={name} size="xs" variant="default" leftSection={<Download size={14} />}>
              下载原图
            </Button>
          </Group>
        )}
      </Stack>
    </Modal>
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
  const color = card.decision === 'pending' ? 'yellow' : card.decision === 'approved' ? 'teal' : 'gray'
  const title = card.device_name ? `[${card.device_name}] 操作确认` : '操作确认'

  return (
    <Card
      padding="sm"
      maw={{ base: '100%', sm: '85%' }}
      style={{ borderColor: card.decision === 'pending' ? 'var(--mantine-color-yellow-5)' : undefined }}
    >
      <Stack gap="xs">
        <Group justify="space-between" gap="xs">
          <Group gap="xs">
            <CircleAlert size={16} color="var(--mantine-color-yellow-6)" />
            <Text fw={600} size="sm">{title}</Text>
          </Group>
          <Badge size="xs" color={color}>{status}</Badge>
        </Group>

        {crossDevice && <Text size="xs" c="dimmed">目标设备：<Code fz="xs">{card.target_device_id}</Code></Text>}
        <Text size="sm">{card.summary}</Text>

        {card.attachment_id && (
          <Anchor href={api.attachment(card.attachment_id, 'content')} target="_blank" rel="noreferrer">
            <Image src={api.attachment(card.attachment_id, 'thumb')} alt="操作截图" radius="sm" mah={200} fit="contain" />
          </Anchor>
        )}

        {card.decision === 'pending' && (
          <Group justify="flex-end" gap="xs" wrap="wrap">
            <Button size="xs" variant="default" disabled={busy} onClick={() => decision.mutate(false)}>拒绝</Button>
            {!crossDevice && !card.device_name && device.id !== FREE_CHAT_ID && !device.revoked && (
              <Button size="xs" variant="light" color="orange" disabled={busy} onClick={() => approveAll.mutate()}>
                确认并免确认
              </Button>
            )}
            <Button size="xs" disabled={busy} onClick={() => decision.mutate(true)}>确认执行</Button>
          </Group>
        )}

        {(decision.isError || approveAll.isError) && (
          <Alert color="red" variant="light">{errorText(decision.error ?? approveAll.error)}</Alert>
        )}
      </Stack>
    </Card>
  )
}
