import { Fragment, lazy, Suspense, useEffect, useMemo, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { DragEvent, MouseEvent } from 'react'
import {
  ActionIcon,
  Badge,
  Box,
  Button,
  Center,
  Checkbox,
  FileButton,
  Group,
  Loader,
  Menu,
  Modal,
  Paper,
  Progress,
  ScrollArea,
  Stack,
  Switch,
  Table,
  Text,
  TextInput,
  Tooltip,
  UnstyledButton,
} from '@mantine/core'
import { useDebouncedValue } from '@mantine/hooks'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ArrowUpDown,
  Check,
  ChevronLeft,
  ChevronRight,
  ClipboardPaste,
  Copy,
  Download,
  Ellipsis,
  File,
  FilePlus,
  FileText,
  Folder,
  FolderOpen,
  FolderPlus,
  FolderUp,
  HardDrive,
  Home,
  Link,
  Pencil,
  Plus,
  RefreshCw,
  Scissors,
  Search,
  Trash2,
  Upload,
  X,
} from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import type { Device, Session } from '../api'
import { useRouter } from '../app/router'
import { DeviceFiles, fileSize, join, pageSize, parent } from '../services/files'
import type { FileEntry, SortKey, TextDocument, TransferProgress } from '../services/files'
import { droppedItems } from '../services/file-drop'
import './files.css'

const FileCodeEditor = lazy(() => import('../components/devices/FileCodeEditor'))

type ContextMenuState = { x: number; y: number; entry?: FileEntry }
type MenuAction = {
  label: string
  icon: LucideIcon
  action: () => void
  danger?: boolean
  disabled?: boolean
  dividerBefore?: boolean
}
type ClipboardItem = { path: string; name: string }
type ClipboardState = { op: 'copy' | 'move'; items: ClipboardItem[] }
type InputDialog = {
  title: string
  prompt: string
  name: string
  confirmLabel?: string
  confirm: (name: string, signal: AbortSignal) => Promise<unknown>
}

const kinds: Record<FileEntry['kind'], string> = {
  dir: '文件夹',
  drive: '磁盘',
  file: '文件',
  link: '链接',
  other: '特殊文件',
}
const icons: Record<FileEntry['kind'], LucideIcon> = {
  dir: Folder,
  drive: HardDrive,
  file: File,
  link: Link,
  other: File,
}
const message = (err: unknown) => err instanceof Error ? err.message : '文件操作失败。'

function TransferPanel({
  transfer,
  onCancel,
}: {
  transfer: TransferProgress
  onCancel?: () => void
}) {
  const { direction, path, phase, bytes, total, index, count } = transfer
  const done = phase === '完成'
  const scanning = phase === '扫描'
  const ratio = total ? bytes / total : Math.max(0, index - 1) / Math.max(count, 1)
  const percent = done ? 100 : Math.min(99, Math.floor(100 * ratio))
  const Icon = done ? Check : direction === '上传' ? Upload : Download
  const description = scanning ? (direction === '下载' ? '正在扫描目录' : '正在准备上传')
    : phase === '提交' ? '正在提交文件' : phase === '打包' ? '正在打包'
    : done ? (direction === '上传' ? '上传完成' : '已交给浏览器保存') : '正在' + direction
  return (
    <Box
      px="sm"
      py="xs"
      style={{ flexShrink: 0, borderTop: '1px solid var(--mantine-color-default-border)' }}
    >
      <Stack gap={5}>
        <Group gap="xs" wrap="nowrap">
          <Icon
            size={16}
            style={{ flexShrink: 0 }}
            color={done ? 'var(--mantine-color-teal-6)' : 'var(--mantine-color-blue-5)'}
          />
          <Text size="xs" fw={600} style={{ flexShrink: 0 }}>{description}</Text>
          <Text size="xs" c="dimmed" flex={1} miw={0} truncate="start" title={path}>{path}</Text>
          {!scanning && <Text size="xs" fw={600} className="tabular-nums">{percent}%</Text>}
          {!done && onCancel && (
            <Button
              size="compact-xs"
              variant="subtle"
              color="red"
              leftSection={<X size={13} />}
              onClick={onCancel}
            >
              取消
            </Button>
          )}
        </Group>
        {scanning ? (
          <Progress aria-label={description} size="sm" value={100} striped animated />
        ) : (
          <Progress aria-label={direction + '进度'} size="sm" color={done ? 'teal' : 'blue'} value={percent} />
        )}
        <Group justify="space-between" gap={4}>
          <Text size="xs" c="dimmed">
            {scanning ? '已找到 ' + count + ' 个文件' : count ? index + ' / ' + count + ' 个文件' : '空目录'}
          </Text>
          {!scanning && (
            <Text size="xs" c="dimmed" className="tabular-nums">
              {fileSize(bytes)} / {fileSize(total)}
            </Text>
          )}
        </Group>
      </Stack>
    </Box>
  )
}

function SortHeader({
  label,
  column,
  sortBy,
  sortDesc,
  onToggle,
}: {
  label: string
  column: SortKey
  sortBy: SortKey
  sortDesc: boolean
  onToggle: (column: SortKey) => void
}) {
  const active = sortBy === column
  const Icon = !active ? ArrowUpDown : sortDesc ? ArrowDown : ArrowUp
  return (
    <UnstyledButton onClick={() => onToggle(column)} style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
      <Text span size="xs" fw={600} c={active ? undefined : 'dimmed'}>{label}</Text>
      <Icon size={12} style={{ opacity: active ? 1 : 0.45 }} />
    </UnstyledButton>
  )
}

export function FilesPage({ device, session }: { device: Device; session: Session }) {
  const windows = !device.ssh_managed && device.platform === 'windows'
  const root = windows ? '' : '/'
  const online = !device.revoked && !device.is_demo && ['online', 'unstable'].includes(device.conn_state)
  const { registerGuard } = useRouter()
  const api = useMemo(() => new DeviceFiles(device.id, session.csrf_token), [device.id, session.csrf_token])

  const [history, setHistory] = useState({ paths: [root as string], index: 0 })
  const dir = history.paths[history.index]
  const [address, setAddress] = useState(dir)
  const [offset, setOffset] = useState(0)
  const [filterText, setFilterText] = useState('')
  const [debouncedFilter] = useDebouncedValue(filterText, 250)
  const [sortBy, setSortBy] = useState<SortKey>('name')
  const [sortDesc, setSortDesc] = useState(false)
  const [overwriteUpload, setOverwriteUpload] = useState(false)

  const [selected, setSelected] = useState<string[]>([])
  const [lastAnchor, setLastAnchor] = useState('')
  const [clipboard, setClipboard] = useState<ClipboardState | null>(null)
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null)
  const [dialog, setDialog] = useState<InputDialog | null>(null)
  const [doc, setDoc] = useState<TextDocument | null>(null)
  const [busy, setBusy] = useState('')
  const [transfer, setTransfer] = useState<TransferProgress | null>(null)
  const [dropTarget, setDropTarget] = useState<string | null>(null)

  const active = useRef<AbortController | null>(null)
  const folderInput = useRef<HTMLInputElement>(null)
  const uploadDir = useRef('')
  const resetFileButton = useRef<() => void>(null)

  const listing = useQuery({
    queryKey: ['device-files', device.id, dir, offset, debouncedFilter, sortBy, sortDesc],
    queryFn: ({ signal }) => api.list(dir, offset, signal, { query: debouncedFilter, sortBy, sortDesc }),
    enabled: online,
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
  })
  const entries = listing.data?.entries ?? []
  const total = listing.data?.total ?? 0
  const selectedSet = useMemo(() => new Set(selected), [selected])
  const selectedEntries = useMemo(
    () => entries.filter(item => selectedSet.has(item.name)),
    [entries, selectedSet],
  )
  const selectableEntries = useMemo(
    () => entries.filter(item => item.kind !== 'drive'),
    [entries],
  )
  const allSelected = selectableEntries.length > 0 && selectableEntries.every(item => selectedSet.has(item.name))
  const someSelected = selectedEntries.length > 0 && !allSelected
  const dirty = Boolean(
    doc && (doc.text !== doc.original || doc.breaks !== doc.originalBreaks || doc.eol !== doc.originalEol),
  )

  useEffect(() => () => active.current?.abort(), [])
  useEffect(() => {
    setOffset(0)
    setSelected([])
  }, [debouncedFilter, sortBy, sortDesc])
  useEffect(() => {
    if (transfer?.phase !== '完成') return
    const timer = window.setTimeout(() => setTransfer(null), 3500)
    return () => window.clearTimeout(timer)
  }, [transfer])
  useEffect(() => {
    const preventOpen = (event: globalThis.DragEvent) => {
      if (event.dataTransfer?.types.includes('Files')) event.preventDefault()
      if (event.type === 'drop') setDropTarget(null)
    }
    const reset = () => setDropTarget(null)
    window.addEventListener('dragover', preventOpen)
    window.addEventListener('drop', preventOpen)
    window.addEventListener('dragend', reset)
    window.addEventListener('blur', reset)
    return () => {
      window.removeEventListener('dragover', preventOpen)
      window.removeEventListener('drop', preventOpen)
      window.removeEventListener('dragend', reset)
      window.removeEventListener('blur', reset)
    }
  }, [])
  useEffect(() => {
    if (!busy && !dirty) return
    const warn = (event: BeforeUnloadEvent) => { event.preventDefault(); event.returnValue = true }
    window.addEventListener('beforeunload', warn)
    const release = registerGuard(() => window.confirm(busy ? '文件操作尚未完成，确定离开？' : '有未保存的编辑，确定离开？'))
    return () => { release(); window.removeEventListener('beforeunload', warn) }
  }, [registerGuard, busy, dirty])
  useEffect(() => {
    if (listing.data && offset && offset >= total) setOffset(Math.max(0, offset - pageSize))
  }, [listing.data, total, offset])
  useEffect(() => {
    if (!online) setContextMenu(null)
  }, [online])

  function go(path: string, index?: number) {
    if (busy) return
    setContextMenu(null)
    setSelected([])
    setLastAnchor('')
    setFilterText('')
    setAddress(path)
    setOffset(0)
    if (index !== undefined) setHistory({ ...history, index })
    else if (path !== dir) setHistory({ paths: [...history.paths.slice(0, history.index + 1), path], index: history.index + 1 })
    else void listing.refetch()
  }

  function goAddress() {
    let path = windows ? address.replaceAll('\\', '/') : address
    if (windows && /^[a-z]:$/i.test(path)) path += '/'
    if (path.length > (windows ? 3 : 1)) path = path.replace(/\/+$/, '')
    go(path || root)
  }

  function toggleSort(column: SortKey) {
    if (sortBy === column) setSortDesc(prev => !prev)
    else {
      setSortBy(column)
      setSortDesc(column === 'modified' || column === 'size')
    }
  }

  function cancelActive() {
    if (!active.current) return
    active.current.abort()
    notifications.show({ color: 'gray', message: '已取消当前文件操作' })
  }

  async function run<T>(
    label: string,
    work: (signal: AbortSignal) => Promise<T>,
    options?: { refresh?: boolean; silent?: boolean },
  ): Promise<T | undefined> {
    if (active.current || !online) return undefined
    const controller = new AbortController()
    active.current = controller
    setTransfer(null)
    setBusy(label)
    try {
      const result = await work(controller.signal)
      if (!controller.signal.aborted) {
        setDialog(null)
        if (!options?.silent && options?.refresh && label !== '上传') {
          notifications.show({ color: 'teal', message: label + '完成' })
        }
      }
      return result
    } catch (e) {
      if (!controller.signal.aborted) notifications.show({ color: 'red', message: message(e), autoClose: 6500 })
      return undefined
    } finally {
      setTransfer(value => value?.phase === '完成' ? value : null)
      if (options?.refresh && !controller.signal.aborted) void listing.refetch()
      active.current = null
      setBusy('')
    }
  }

  function open(entry: FileEntry) {
    const path = join(dir, entry.name)
    if (entry.kind === 'drive' || entry.kind === 'dir') go(path)
    else if (entry.kind === 'file') void run('读取文本', async signal => {
      const file = await api.openText(path, entry, signal, setTransfer)
      if (!signal.aborted) setDoc(file)
    })
  }

  function uploadFiles(files: File[], destination: string) {
    const items = files.map(file => ({ relative: file.webkitRelativePath || file.name, file }))
    if (!items.length) return
    void run('上传', signal => api.uploadTree(destination, items, signal, setTransfer, overwriteUpload), { refresh: true })
  }

  function chooseUpload(destination: string, folder: boolean) {
    const input = folderInput.current
    if (!input) return
    input.value = ''
    input.toggleAttribute('webkitdirectory', folder)
    uploadDir.current = destination
    input.click()
  }

  function openNewFileDialog(destination: string) {
    setDialog({
      title: '新建文件',
      prompt: '文件名称',
      name: '',
      confirmLabel: '创建并编辑',
      confirm: async (name, signal) => {
        const path = join(destination, name)
        const version = await api.createFile(path, signal)
        if (!signal.aborted) {
          setDoc({
            path,
            text: '',
            original: '',
            encoding: 'utf-8',
            bom: false,
            eol: windows ? '\r\n' : '\n',
            originalEol: windows ? '\r\n' : '\n',
            breaks: null,
            originalBreaks: null,
            expected: version,
          })
        }
      },
    })
  }

  function openNewFolderDialog(destination: string) {
    setDialog({
      title: '新建文件夹',
      prompt: '文件夹名称',
      name: '',
      confirm: (name, signal) => api.change('mkdir', join(destination, name), signal),
    })
  }

  function confirmDelete(targets: FileEntry[]) {
    const deletable = targets.filter(item => item.kind !== 'drive')
    if (!deletable.length) return
    const single = deletable.length === 1 ? deletable[0] : null
    const pathLabel = single
      ? join(dir, single.name) + (single.kind === 'dir' ? ' 及其全部内容' : '')
      : `${deletable.length} 个项目（含子目录内容）`
    modals.openConfirmModal({
      title: '永久删除',
      centered: true,
      children: (
        <Text size="sm" style={{ overflowWrap: 'anywhere' }}>
          确定从「{device.name}」永久删除 {pathLabel}？此操作无法撤销。
        </Text>
      ),
      labels: { confirm: '永久删除', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => {
        void run('删除', async signal => {
          for (const item of deletable) {
            signal.throwIfAborted()
            await api.change('delete', join(dir, item.name), signal)
          }
          setSelected([])
        }, { refresh: true })
      },
    })
  }

  function downloadEntries(targets: FileEntry[]) {
    const downloadable = targets.filter(item => item.kind === 'file' || item.kind === 'dir')
    if (!downloadable.length) return
    void run('下载', async signal => {
      const result = await api.saveDownloadMany(dir, downloadable, signal, setTransfer)
      if (!signal.aborted && result.skipped > 0) {
        notifications.show({
          color: 'orange',
          message: `打包下载完成，已跳过 ${result.skipped} 个符号链接或特殊文件。`,
        })
      }
    })
  }

  function stageClipboard(op: 'copy' | 'move', targets: FileEntry[]) {
    const valid = targets.filter(item => item.kind !== 'drive' && (op === 'move' || item.kind === 'file' || item.kind === 'dir'))
    if (!valid.length) return
    setClipboard({
      op,
      items: valid.map(item => ({ name: item.name, path: join(dir, item.name) })),
    })
  }

  function paste(destination: string) {
    if (!clipboard || !clipboard.items.length) return
    const { op, items } = clipboard
    if (items.length === 1) {
      const only = items[0]
      const same = join(destination, only.name) === only.path
      if (same && op === 'move') {
        notifications.show({ message: '该项目已经在当前目录。' })
        return
      }
      const applySingle = async (targetName: string, signal: AbortSignal) => {
        await api.change(op, only.path, signal, join(destination, targetName))
        setClipboard(null)
      }
      if (same) {
        setDialog({ title: '复制', prompt: '请输入副本名称', name: only.name, confirm: applySingle })
      } else {
        void run(op === 'copy' ? '复制' : '移动', signal => applySingle(only.name, signal), { refresh: true })
      }
      return
    }
    void run(op === 'copy' ? '批量复制' : '批量移动', async signal => {
      for (const item of items) {
        signal.throwIfAborted()
        const target = join(destination, item.name)
        if (target === item.path && op === 'move') continue
        await api.change(op, item.path, signal, target)
      }
      setClipboard(null)
    }, { refresh: true })
  }

  function destinationAt(event: DragEvent) {
    const row = event.target instanceof Element ? event.target.closest<HTMLElement>('[data-drop-path]') : null
    return row?.dataset.dropPath ?? dir
  }

  function dropError(destination: string) {
    if (!online) return '设备离线，无法上传'
    if (busy || active.current) return '请等待当前操作完成'
    if (dialog || doc) return '请先关闭弹窗'
    if (!listing.isSuccess) return '请先打开可用目录'
    if (!destination) return '请拖到目标磁盘上'
    return ''
  }

  function dragOver(event: DragEvent) {
    if (!event.dataTransfer.types.includes('Files')) return
    event.preventDefault()
    const destination = destinationAt(event)
    event.dataTransfer.dropEffect = dropError(destination) ? 'none' : 'copy'
    setContextMenu(null)
    setDropTarget(destination)
  }

  function drop(event: DragEvent) {
    if (!event.dataTransfer.types.includes('Files')) return
    event.preventDefault()
    setDropTarget(null)
    const destination = destinationAt(event)
    const reason = dropError(destination)
    if (reason) {
      notifications.show({ color: 'orange', message: reason })
      return
    }
    const data = event.dataTransfer
    void run('上传', async signal => {
      setTransfer({ direction: '上传', phase: '扫描', path: destination, bytes: 0, total: 0, index: 0, count: 0 })
      const items = await droppedItems(data, signal)
      await api.uploadTree(destination, items, signal, setTransfer, overwriteUpload)
    }, { refresh: true })
  }

  function handleRowClick(entry: FileEntry, event: MouseEvent) {
    if (entry.kind === 'drive') {
      setSelected([entry.name])
      setLastAnchor(entry.name)
      return
    }
    if (event.shiftKey && lastAnchor) {
      const start = entries.findIndex(item => item.name === lastAnchor)
      const end = entries.findIndex(item => item.name === entry.name)
      if (start !== -1 && end !== -1) {
        const [from, to] = start < end ? [start, end] : [end, start]
        const range = entries.slice(from, to + 1).filter(item => item.kind !== 'drive').map(item => item.name)
        setSelected(range)
        return
      }
    }
    if (event.ctrlKey || event.metaKey) {
      setSelected(prev => prev.includes(entry.name) ? prev.filter(n => n !== entry.name) : [...prev, entry.name])
      setLastAnchor(entry.name)
      return
    }
    setSelected([entry.name])
    setLastAnchor(entry.name)
  }

  function toggleCheckbox(entry: FileEntry, checked: boolean) {
    if (entry.kind === 'drive') return
    setSelected(prev => checked
      ? (prev.includes(entry.name) ? prev : [...prev, entry.name])
      : prev.filter(n => n !== entry.name))
    setLastAnchor(entry.name)
  }

  function buildActions(entry?: FileEntry): MenuAction[] {
    const items: MenuAction[] = []
    const path = entry ? join(dir, entry.name) : dir
    const folder = entry?.kind === 'dir' || entry?.kind === 'drive'
    const destination = folder ? path : dir
    const multiTargets = entry && selectedSet.has(entry.name) && selectedEntries.length > 1
      ? selectedEntries
      : entry ? [entry] : []

    if (entry) {
      if (multiTargets.length === 1) {
        if (folder) items.push({ label: '打开', icon: FolderOpen, action: () => open(entry) })
        if (entry.kind === 'file') items.push({ label: '以文本打开', icon: FileText, action: () => open(entry) })
      }
      if (multiTargets.some(item => item.kind === 'file' || item.kind === 'dir')) {
        items.push({
          label: multiTargets.length > 1 ? `打包下载 (${multiTargets.length})` : '下载',
          icon: Download,
          action: () => downloadEntries(multiTargets),
        })
      }
      if (multiTargets.length === 1 && entry.kind !== 'drive') {
        items.push({
          label: '重命名',
          icon: Pencil,
          action: () => setDialog({
            title: '重命名',
            prompt: '新名称',
            name: entry.name,
            confirm: (name, signal) => api.change('rename', path, signal, join(dir, name)),
          }),
        })
      }
      if (multiTargets.every(item => item.kind !== 'drive')) {
        const canCopy = multiTargets.every(item => item.kind === 'file' || item.kind === 'dir')
        items.push(
          {
            label: multiTargets.length > 1 ? `复制 (${multiTargets.length})` : '复制',
            icon: Copy,
            disabled: !canCopy,
            action: () => stageClipboard('copy', multiTargets),
          },
          {
            label: multiTargets.length > 1 ? `移动 (${multiTargets.length})` : '移动',
            icon: Scissors,
            action: () => stageClipboard('move', multiTargets),
          },
        )
      }
    }

    if (destination && multiTargets.length <= 1) {
      let addedSeparator = false
      const pushWithDivider = (act: MenuAction) => {
        if (!addedSeparator && items.length > 0) {
          act.dividerBefore = true
          addedSeparator = true
        }
        items.push(act)
      }
      if (clipboard) {
        pushWithDivider({
          label: folder ? '粘贴到此文件夹' : '粘贴',
          icon: ClipboardPaste,
          action: () => paste(destination),
        })
      }
      pushWithDivider({
        label: '上传文件',
        icon: Upload,
        action: () => chooseUpload(destination, false),
      })
      items.push(
        { label: '上传文件夹', icon: FolderUp, action: () => chooseUpload(destination, true) },
        { label: '新建文件', icon: FilePlus, action: () => openNewFileDialog(destination) },
        { label: '新建文件夹', icon: FolderPlus, action: () => openNewFolderDialog(destination) },
      )
    }

    if (multiTargets.length > 0 && multiTargets.every(item => item.kind !== 'drive')) {
      items.push({
        label: multiTargets.length > 1 ? `删除 (${multiTargets.length})` : '删除',
        icon: Trash2,
        danger: true,
        dividerBefore: true,
        action: () => confirmDelete(multiTargets),
      })
    }

    if (!entry) {
      items.push(
        {
          label: '后退',
          icon: ArrowLeft,
          disabled: history.index === 0,
          dividerBefore: items.length > 0,
          action: () => go(history.paths[history.index - 1], history.index - 1),
        },
        {
          label: '前进',
          icon: ArrowRight,
          disabled: history.index === history.paths.length - 1,
          action: () => go(history.paths[history.index + 1], history.index + 1),
        },
        {
          label: '上一级',
          icon: ArrowUp,
          disabled: dir === root,
          action: () => go(parent(dir)),
        },
        { label: '刷新', icon: RefreshCw, action: () => void listing.refetch() },
      )
    }
    return items
  }

  function showContextMenu(x: number, y: number, entry?: FileEntry) {
    if (busy || !online || !listing.data) return
    if (entry && !selectedSet.has(entry.name)) {
      setSelected([entry.name])
      setLastAnchor(entry.name)
    }
    setContextMenu({ x, y, entry })
  }

  function closeText() {
    if (busy) return
    if (!dirty) {
      setDoc(null)
      return
    }
    modals.openConfirmModal({
      title: '放弃未保存的修改',
      centered: true,
      children: <Text size="sm">当前文件有未保存的修改，确定关闭并放弃这些改动？</Text>,
      labels: { confirm: '放弃修改', cancel: '继续编辑' },
      confirmProps: { color: 'red' },
      onConfirm: () => setDoc(null),
    })
  }

  function saveText() {
    if (!doc || !dirty || busy || !online) return
    const snapshot = doc
    void run('保存', async signal => {
      const nextVersion = await api.saveText(snapshot, signal, setTransfer)
      if (!signal.aborted) {
        setDoc(current => current && current.path === snapshot.path ? {
          ...current,
          original: snapshot.text,
          originalBreaks: snapshot.breaks,
          originalEol: snapshot.eol,
          encoding: snapshot.encoding === 'gb18030' ? 'utf-8' : snapshot.encoding,
          expected: nextVersion,
        } : current)
        notifications.show({ color: 'teal', message: '已保存' })
      }
    }, { refresh: true, silent: true })
  }

  const navBtn = (label: string, Icon: LucideIcon, action: () => void, disabled = false) => (
    <Tooltip label={label} openDelay={400}>
      <ActionIcon
        size="sm"
        variant="subtle"
        color="gray"
        aria-label={label}
        onClick={action}
        disabled={disabled || !!busy}
      >
        <Icon size={16} />
      </ActionIcon>
    </Tooltip>
  )

  const canWriteHere = Boolean(online && dir && listing.isSuccess && !busy)

  return (
    <Box
      className="gh-files"
      data-dragging={dropTarget !== null}
      onDragEnter={dragOver}
      onDragOver={dragOver}
      onDrop={drop}
      onDragLeave={event => {
        if (!(event.relatedTarget instanceof Node) || !event.currentTarget.contains(event.relatedTarget)) {
          setDropTarget(null)
        }
      }}
    >
      {dropTarget !== null && (
        <Paper className="gh-files-drop" shadow="md" withBorder p="xs" role="status">
          <Group wrap="nowrap" gap="xs">
            <Upload size={17} style={{ flexShrink: 0 }} />
            <Text size="sm" fw={600} truncate="start">
              {dropError(dropTarget) || `松开即可上传到 ${dropTarget}${overwriteUpload ? '（覆盖同名）' : ''}`}
            </Text>
          </Group>
        </Paper>
      )}

      {/* 导航与路径栏 */}
      <Group gap={6} px="sm" pt="xs" pb={6} wrap="nowrap">
        {navBtn('后退', ArrowLeft, () => go(history.paths[history.index - 1], history.index - 1), history.index === 0)}
        {navBtn('前进', ArrowRight, () => go(history.paths[history.index + 1], history.index + 1), history.index === history.paths.length - 1)}
        {navBtn('上一级', ArrowUp, () => go(parent(dir)), dir === root)}
        {navBtn(windows ? '所有磁盘' : '根目录', Home, () => go(root))}
        <TextInput
          flex={1}
          miw={64}
          size="xs"
          aria-label="文件路径"
          placeholder={windows ? '此电脑 · 所有磁盘' : '/'}
          value={address}
          onChange={event => setAddress(event.currentTarget.value)}
          onKeyDown={event => {
            if (event.key === 'Enter') goAddress()
            if (event.key === 'Escape') setAddress(dir)
          }}
        />
        {navBtn('刷新', RefreshCw, () => void listing.refetch(), !online || listing.isFetching)}
      </Group>

      {/* 工具操作栏 + 目录内筛选 */}
      <Group
        gap="xs"
        px="sm"
        pb="xs"
        justify="space-between"
        wrap="wrap"
        style={{ borderBottom: '1px solid var(--mantine-color-default-border)' }}
      >
        <Group gap="xs" wrap="wrap">
          <FileButton
            resetRef={resetFileButton}
            multiple
            onChange={files => {
              if (files.length && dir) uploadFiles(files, dir)
              resetFileButton.current?.()
            }}
          >
            {props => (
              <Button
                {...props}
                size="compact-xs"
                variant="light"
                leftSection={<Upload size={14} />}
                disabled={!canWriteHere}
              >
                上传文件
              </Button>
            )}
          </FileButton>
          <Button
            size="compact-xs"
            variant="default"
            leftSection={<FolderUp size={14} />}
            disabled={!canWriteHere}
            onClick={() => chooseUpload(dir, true)}
          >
            上传文件夹
          </Button>
          <Menu position="bottom-start" shadow="md" width={160}>
            <Menu.Target>
              <Button
                size="compact-xs"
                variant="default"
                leftSection={<Plus size={14} />}
                disabled={!canWriteHere}
              >
                新建
              </Button>
            </Menu.Target>
            <Menu.Dropdown>
              <Menu.Item leftSection={<FilePlus size={15} />} onClick={() => openNewFileDialog(dir)}>
                新建文件
              </Menu.Item>
              <Menu.Item leftSection={<FolderPlus size={15} />} onClick={() => openNewFolderDialog(dir)}>
                新建文件夹
              </Menu.Item>
            </Menu.Dropdown>
          </Menu>
          <Switch
            size="xs"
            label="覆盖同名"
            checked={overwriteUpload}
            onChange={event => setOverwriteUpload(event.currentTarget.checked)}
            disabled={!!busy}
          />
        </Group>

        <TextInput
          size="xs"
          w={{ base: '100%', sm: 220 }}
          aria-label="筛选当前目录"
          placeholder="筛选当前目录..."
          leftSection={<Search size={14} />}
          rightSection={filterText ? (
            <ActionIcon size="xs" variant="subtle" color="gray" aria-label="清除筛选" onClick={() => setFilterText('')}>
              <X size={12} />
            </ActionIcon>
          ) : null}
          value={filterText}
          onChange={event => setFilterText(event.currentTarget.value)}
          disabled={!online || !dir}
        />
      </Group>

      {/* 剪贴板条 */}
      {clipboard && (
        <Group
          gap="xs"
          wrap="nowrap"
          px="sm"
          py={6}
          style={{
            background: 'var(--mantine-color-blue-light)',
            borderBottom: '1px solid var(--mantine-color-default-border)',
          }}
        >
          <Text size="xs" c="blue" flex={1} truncate>
            待{clipboard.op === 'copy' ? '复制' : '移动'}
            {clipboard.items.length === 1
              ? `「${clipboard.items[0].name}」`
              : ` ${clipboard.items.length} 个项目`}
            ，切换到目标目录后点击粘贴
          </Text>
          <Button size="compact-xs" variant="filled" leftSection={<ClipboardPaste size={13} />} onClick={() => paste(dir)} disabled={!canWriteHere}>
            粘贴到此目录
          </Button>
          {navBtn('清空剪贴板', X, () => setClipboard(null))}
        </Group>
      )}

      {/* 批量操作栏 */}
      {selectedEntries.length > 0 && dir && (
        <Group
          gap="xs"
          wrap="wrap"
          px="sm"
          py={6}
          style={{ borderBottom: '1px solid var(--mantine-color-default-border)' }}
        >
          <Badge size="sm" variant="light">{selectedEntries.length} 项已选</Badge>
          <Button
            size="compact-xs"
            variant="light"
            leftSection={<Download size={13} />}
            disabled={!!busy || !selectedEntries.some(i => i.kind === 'file' || i.kind === 'dir')}
            onClick={() => downloadEntries(selectedEntries)}
          >
            下载
          </Button>
          <Button
            size="compact-xs"
            variant="default"
            leftSection={<Copy size={13} />}
            disabled={!!busy || !selectedEntries.every(i => i.kind === 'file' || i.kind === 'dir')}
            onClick={() => stageClipboard('copy', selectedEntries)}
          >
            复制
          </Button>
          <Button
            size="compact-xs"
            variant="default"
            leftSection={<Scissors size={13} />}
            disabled={!!busy}
            onClick={() => stageClipboard('move', selectedEntries)}
          >
            移动
          </Button>
          <Button
            size="compact-xs"
            variant="light"
            color="red"
            leftSection={<Trash2 size={13} />}
            disabled={!!busy}
            onClick={() => confirmDelete(selectedEntries)}
          >
            删除
          </Button>
          <Button size="compact-xs" variant="subtle" color="gray" onClick={() => setSelected([])}>
            取消选择
          </Button>
        </Group>
      )}

      {/* 文件夹上传专用隐藏选择器 */}
      <input
        type="file"
        multiple
        hidden
        ref={folderInput}
        onChange={event => {
          const files = Array.from(event.currentTarget.files ?? [])
          if (files.length) uploadFiles(files, uploadDir.current)
        }}
      />

      {/* 文件列表主体（Mantine ScrollArea + Table） */}
      <ScrollArea
        style={{ flex: 1, minHeight: 0 }}
        onContextMenu={event => {
          event.preventDefault()
          showContextMenu(event.clientX, event.clientY)
        }}
      >
        {!online ? (
          <Center h={240}><Text size="sm" c="dimmed">设备离线或不可用</Text></Center>
        ) : listing.isPending ? (
          <Center h={240}><Loader size="sm" /></Center>
        ) : listing.isError ? (
          <Center h={240}><Text c="red" size="sm">{message(listing.error)}</Text></Center>
        ) : (
          <>
            <Table stickyHeader highlightOnHover layout="fixed" verticalSpacing={6} horizontalSpacing="sm" fz="xs">
              <Table.Thead>
                <Table.Tr>
                  <Table.Th w={36}>
                    {dir && (
                      <Checkbox
                        size="xs"
                        aria-label="全选当前页"
                        checked={allSelected}
                        indeterminate={someSelected}
                        disabled={selectableEntries.length === 0 || !!busy}
                        onChange={event => {
                          if (event.currentTarget.checked) setSelected(selectableEntries.map(i => i.name))
                          else setSelected([])
                        }}
                      />
                    )}
                  </Table.Th>
                  <Table.Th>
                    <SortHeader label="名称" column="name" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </Table.Th>
                  <Table.Th w={84} visibleFrom="sm">
                    <SortHeader label="类型" column="kind" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </Table.Th>
                  <Table.Th w={105}>
                    <SortHeader label="大小" column="size" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </Table.Th>
                  <Table.Th w={175} visibleFrom="sm">
                    <SortHeader label="修改时间" column="modified" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </Table.Th>
                  <Table.Th w={40} />
                </Table.Tr>
              </Table.Thead>
              <Table.Tbody>
                {entries.map(entry => {
                  const Icon = icons[entry.kind]
                  const target = entry.kind === 'dir' || entry.kind === 'drive' ? join(dir, entry.name) : undefined
                  const isSelected = selectedSet.has(entry.name)
                  const isDropActive = Boolean(target && target === dropTarget && !dropError(dropTarget))
                  const rowActions = buildActions(entry)
                  return (
                    <Table.Tr
                      key={entry.name}
                      bg={isSelected ? 'var(--mantine-color-blue-light)' : undefined}
                      data-drop-path={target}
                      data-drop-active={isDropActive}
                      tabIndex={0}
                      style={{ cursor: 'default', userSelect: 'none' }}
                      onClick={event => handleRowClick(entry, event)}
                      onDoubleClick={() => !busy && open(entry)}
                      onKeyDown={event => {
                        if (event.target !== event.currentTarget || busy) return
                        if (event.key === 'Enter') open(entry)
                        if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
                          event.preventDefault()
                          const rect = event.currentTarget.getBoundingClientRect()
                          showContextMenu(rect.left + 24, rect.bottom, entry)
                        }
                      }}
                      onContextMenu={event => {
                        event.preventDefault()
                        event.stopPropagation()
                        showContextMenu(event.clientX, event.clientY, entry)
                      }}
                    >
                      <Table.Td onClick={event => event.stopPropagation()}>
                        {entry.kind !== 'drive' && (
                          <Checkbox
                            size="xs"
                            aria-label={`选择 ${entry.name}`}
                            checked={isSelected}
                            disabled={!!busy}
                            onChange={event => toggleCheckbox(entry, event.currentTarget.checked)}
                          />
                        )}
                      </Table.Td>
                      <Table.Td style={{ maxWidth: 0 }}>
                        <Group gap={8} wrap="nowrap">
                          <Icon
                            size={16}
                            style={{ flexShrink: 0 }}
                            color={entry.kind === 'dir' ? 'var(--mantine-color-yellow-6)' : 'var(--mantine-color-blue-5)'}
                          />
                          <Text size="sm" truncate title={entry.name} className="gh-files-name-text">
                            {entry.name}
                          </Text>
                        </Group>
                      </Table.Td>
                      <Table.Td visibleFrom="sm" c="dimmed">{kinds[entry.kind]}</Table.Td>
                      <Table.Td c="dimmed" className="tabular-nums">
                        {entry.kind === 'file' ? fileSize(entry.size) : '—'}
                      </Table.Td>
                      <Table.Td visibleFrom="sm" c="dimmed" className="tabular-nums">
                        {entry.modified ? new Date(entry.modified).toLocaleString() : '—'}
                      </Table.Td>
                      <Table.Td onClick={event => event.stopPropagation()}>
                        <Menu position="bottom-end" withinPortal shadow="md" width={190}>
                          <Menu.Target>
                            <ActionIcon size="sm" variant="subtle" color="gray" aria-label="更多操作" disabled={!!busy}>
                              <Ellipsis size={16} />
                            </ActionIcon>
                          </Menu.Target>
                          <Menu.Dropdown>
                            {rowActions.map(item => (
                              <Fragment key={item.label}>
                                {item.dividerBefore && <Menu.Divider />}
                                <Menu.Item
                                  leftSection={<item.icon size={15} />}
                                  color={item.danger ? 'red' : undefined}
                                  disabled={item.disabled}
                                  onClick={item.action}
                                >
                                  {item.label}
                                </Menu.Item>
                              </Fragment>
                            ))}
                          </Menu.Dropdown>
                        </Menu>
                      </Table.Td>
                    </Table.Tr>
                  )
                })}
              </Table.Tbody>
            </Table>
            {!total && (
              <Center h={180}>
                <Text size="sm" c="dimmed">
                  {debouncedFilter ? '没有匹配筛选条件的项目' : dir ? '拖入文件或文件夹上传，也可右键或点击上方工具栏操作' : '未发现磁盘'}
                </Text>
              </Center>
            )}
          </>
        )}
      </ScrollArea>

      {/* 传输进度条 */}
      {transfer && !doc && <TransferPanel transfer={transfer} onCancel={busy ? cancelActive : undefined} />}

      {/* 底栏 */}
      <Group
        gap="xs"
        wrap="nowrap"
        px="sm"
        py={6}
        style={{ borderTop: '1px solid var(--mantine-color-default-border)', flexShrink: 0 }}
      >
        <Badge size="sm" variant="light">{device.ssh_managed ? 'SFTP' : 'Agent'}</Badge>
        {(busy || listing.isFetching) && <Loader size={13} />}
        <Text size="xs" c="dimmed" flex={1} truncate>
          {busy || `${total} 项 · 双击打开，右键操作，支持多选与拖入上传`}
        </Text>
        {total > pageSize && (
          <>
            {navBtn('上一页', ChevronLeft, () => setOffset(offset - pageSize), offset === 0)}
            <Text size="xs" className="tabular-nums">{offset / pageSize + 1} / {Math.ceil(total / pageSize)}</Text>
            {navBtn('下一页', ChevronRight, () => setOffset(offset + pageSize), offset + pageSize >= total)}
          </>
        )}
      </Group>

      {/* 右键菜单（Mantine v9 原生 Menu） */}
      <Menu
        opened={!!contextMenu}
        onChange={opened => { if (!opened) setContextMenu(null) }}
        position="bottom-start"
        withinPortal
        shadow="md"
        width={200}
      >
        <Menu.Target>
          <Box
            style={{
              position: 'fixed',
              left: contextMenu?.x ?? 0,
              top: contextMenu?.y ?? 0,
              width: 1,
              height: 1,
              pointerEvents: 'none',
            }}
          />
        </Menu.Target>
        <Menu.Dropdown onContextMenu={event => event.preventDefault()}>
          {contextMenu && buildActions(contextMenu.entry).map(item => (
            <Fragment key={item.label}>
              {item.dividerBefore && <Menu.Divider />}
              <Menu.Item
                leftSection={<item.icon size={15} />}
                color={item.danger ? 'red' : undefined}
                disabled={item.disabled}
                onClick={() => {
                  setContextMenu(null)
                  item.action()
                }}
              >
                {item.label}
              </Menu.Item>
            </Fragment>
          ))}
        </Menu.Dropdown>
      </Menu>

      {/* 输入类弹窗（重命名 / 新建文件 / 新建文件夹 / 同目录复制副本名） */}
      <Modal opened={!!dialog} onClose={() => !busy && setDialog(null)} title={dialog?.title} centered>
        {dialog && (
          <form
            onSubmit={event => {
              event.preventDefault()
              void run(dialog.title, signal => dialog.confirm(dialog.name.trim(), signal), { refresh: true })
            }}
          >
            <Stack>
              <TextInput
                label={dialog.prompt}
                required
                data-autofocus
                value={dialog.name}
                disabled={!!busy}
                onChange={event => setDialog({ ...dialog, name: event.currentTarget.value })}
              />
              <Group justify="flex-end">
                <Button variant="default" disabled={!!busy} onClick={() => setDialog(null)}>取消</Button>
                <Button type="submit" loading={!!busy} disabled={!online || !dialog.name.trim()}>
                  {dialog.confirmLabel ?? '确定'}
                </Button>
              </Group>
            </Stack>
          </form>
        )}
      </Modal>

      {/* 代码高亮文本编辑器弹窗（Ctrl+S 保存不关闭） */}
      <Modal opened={!!doc} onClose={closeText} size="85%" title="文本编辑器" centered>
        {doc && (
          <Stack
            gap="sm"
            onKeyDownCapture={event => {
              if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
                event.preventDefault()
                event.stopPropagation()
                if (!event.nativeEvent.isComposing && !event.repeat) saveText()
              }
            }}
          >
            <Suspense fallback={<Center h="58vh"><Loader size="sm" /></Center>}>
              <FileCodeEditor key={doc.path} doc={doc} setDoc={setDoc} readOnly={!!busy} />
            </Suspense>
            {transfer && <TransferPanel transfer={transfer} onCancel={busy ? cancelActive : undefined} />}
            <Group justify="space-between" wrap="wrap" gap="xs">
              <Group gap="xs">
                <Badge size="xs" variant="light" color={doc.encoding === 'gb18030' ? 'orange' : 'gray'}>
                  {doc.encoding.toUpperCase()}{doc.bom ? ' BOM' : ''}
                </Badge>
                <Badge size="xs" variant="outline" color="gray">
                  {doc.breaks !== null ? '混合换行' : doc.eol === '\r\n' ? 'CRLF' : doc.eol === '\r' ? 'CR' : 'LF'}
                </Badge>
                {dirty && <Badge size="xs" variant="dot" color="orange">未保存</Badge>}
              </Group>
              <Group gap="xs">
                <Button variant="default" onClick={closeText} disabled={!!busy}>关闭</Button>
                <Button
                  leftSection={<Check size={15} />}
                  disabled={!dirty || !online}
                  loading={!!busy}
                  title="保存 (Ctrl+S / ⌘S)"
                  onClick={saveText}
                >
                  保存
                </Button>
              </Group>
            </Group>
          </Stack>
        )}
      </Modal>
    </Box>
  )
}
