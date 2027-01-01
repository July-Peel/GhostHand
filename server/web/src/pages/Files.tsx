import { Fragment, lazy, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { DragEvent } from 'react'
import { createPortal } from 'react-dom'
import { useQuery } from '@tanstack/react-query'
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
  Terminal,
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
import {
  MfBadge,
  MfButton,
  MfInput,
  MfModal,
  MfProgress,
  MfSpinner,
  MfSwitch,
} from '../ui/Primitives'
import { notifications } from '../ui/Toast'
import './files.css'

const FileCodeEditor = lazy(() => import('../components/devices/FileCodeEditor'))

type MenuAnchor = { x: number; y: number; alignRight?: boolean }
type ContextMenuState = { x: number; y: number; entry?: FileEntry }
type RowMenuState = { anchor: MenuAnchor; entry: FileEntry }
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
type ConfirmDialogState = {
  title: string
  body: string
  confirmLabel: string
  cancelLabel: string
  danger?: boolean
  onConfirm: () => void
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

function useDebouncedValue<T>(value: T, delayMs: number): T {
  const [debounced, setDebounced] = useState(value)
  useEffect(() => {
    const timer = window.setTimeout(() => setDebounced(value), delayMs)
    return () => window.clearTimeout(timer)
  }, [value, delayMs])
  return debounced
}

function MfCheckbox({
  checked,
  indeterminate = false,
  disabled = false,
  ariaLabel,
  onChange,
}: {
  checked: boolean
  indeterminate?: boolean
  disabled?: boolean
  ariaLabel: string
  onChange: (checked: boolean) => void
}) {
  const ref = useRef<HTMLInputElement>(null)
  useEffect(() => {
    if (ref.current) ref.current.indeterminate = indeterminate
  }, [indeterminate])
  return (
    <input
      ref={ref}
      type="checkbox"
      aria-label={ariaLabel}
      checked={checked}
      disabled={disabled}
      onChange={e => onChange(e.currentTarget.checked)}
      className="w-3.5 h-3.5 cursor-pointer align-middle disabled:cursor-not-allowed disabled:opacity-50"
      style={{ accentColor: 'var(--mf-accent)' }}
    />
  )
}

function FloatingMenu({
  anchor,
  items,
  onClose,
}: {
  anchor: MenuAnchor | null
  items: MenuAction[]
  onClose: () => void
}) {
  const menuRef = useRef<HTMLDivElement>(null)
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null)

  useLayoutEffect(() => {
    if (!anchor) {
      setPos(null)
      return
    }
    const el = menuRef.current
    const margin = 8
    const width = el?.offsetWidth ?? 196
    const height = el?.offsetHeight ?? 240
    let left = anchor.alignRight ? anchor.x - width : anchor.x
    let top = anchor.y
    if (left + width > window.innerWidth - margin) {
      left = Math.max(margin, window.innerWidth - width - margin)
    }
    if (left < margin) left = margin
    if (top + height > window.innerHeight - margin) {
      top = Math.max(margin, window.innerHeight - height - margin)
    }
    if (top < margin) top = margin
    setPos({ left, top })
  }, [anchor, items.length])

  useEffect(() => {
    if (!anchor) return
    const onMouseDown = (e: MouseEvent) => {
      const target = e.target as Node | null
      if (menuRef.current && target && menuRef.current.contains(target)) return
      if (target instanceof Element && target.closest('[data-files-menu-trigger]')) return
      onClose()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    const onViewportChange = (e: Event) => {
      if (e.type === 'scroll' && menuRef.current && e.target instanceof Node && menuRef.current.contains(e.target)) return
      onClose()
    }
    window.addEventListener('mousedown', onMouseDown, true)
    window.addEventListener('keydown', onKeyDown)
    window.addEventListener('resize', onViewportChange)
    window.addEventListener('scroll', onViewportChange, true)
    return () => {
      window.removeEventListener('mousedown', onMouseDown, true)
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('resize', onViewportChange)
      window.removeEventListener('scroll', onViewportChange, true)
    }
  }, [anchor, onClose])

  if (!anchor) return null

  return createPortal(
    <div
      ref={menuRef}
      role="menu"
      className="gh-files-menu"
      style={{
        left: pos?.left ?? anchor.x,
        top: pos?.top ?? anchor.y,
        visibility: pos ? 'visible' : 'hidden',
      }}
      onContextMenu={e => e.preventDefault()}
    >
      {items.map(item => {
        const Icon = item.icon
        return (
          <Fragment key={item.label}>
            {item.dividerBefore && <div className="gh-files-menu-divider" role="separator" />}
            <button
              type="button"
              role="menuitem"
              className={`gh-files-menu-item ${item.danger ? 'is-danger' : ''}`}
              disabled={item.disabled}
              onClick={() => {
                onClose()
                item.action()
              }}
            >
              <Icon size={15} className="shrink-0" />
              <span className="truncate">{item.label}</span>
            </button>
          </Fragment>
        )
      })}
    </div>,
    document.body,
  )
}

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
    <div
      className="px-3 py-2 shrink-0 border-t"
      style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
    >
      <div className="flex flex-col gap-1.5">
        <div className="flex items-center gap-2 flex-nowrap">
          <Icon
            size={16}
            className="shrink-0"
            style={{ color: done ? 'var(--mf-ok-fg)' : 'var(--mf-accent)' }}
          />
          <span className="text-[12px] font-semibold shrink-0" style={{ color: 'var(--mf-ink)' }}>
            {description}
          </span>
          <span
            className="text-[12px] flex-1 min-w-0 overflow-hidden text-ellipsis whitespace-nowrap"
            style={{ color: 'var(--mf-muted)', direction: 'rtl', textAlign: 'left' }}
            title={path}
          >
            <span style={{ unicodeBidi: 'plaintext' }}>{path}</span>
          </span>
          {!scanning && (
            <span className="text-[12px] font-semibold tabular-nums shrink-0" style={{ color: 'var(--mf-ink)' }}>
              {percent}%
            </span>
          )}
          {!done && onCancel && (
            <MfButton
              size="xs"
              variant="danger"
              leftIcon={<X size={13} />}
              onClick={onCancel}
            >
              取消
            </MfButton>
          )}
        </div>
        {scanning ? (
          <div className="mf-bar-track" role="progressbar" aria-label={description}>
            <div className="mf-bar-fill gh-files-scan-bar" style={{ width: '100%' }} />
          </div>
        ) : (
          <div role="progressbar" aria-label={direction + '进度'} aria-valuenow={percent} aria-valuemin={0} aria-valuemax={100}>
            <MfProgress value={percent} tone={done ? 'ok' : 'accent'} />
          </div>
        )}
        <div className="flex items-center justify-between gap-2 text-[12px]" style={{ color: 'var(--mf-muted)' }}>
          <span>
            {scanning ? '已找到 ' + count + ' 个文件' : count ? index + ' / ' + count + ' 个文件' : '空目录'}
          </span>
          {!scanning && (
            <span className="tabular-nums">
              {fileSize(bytes)} / {fileSize(total)}
            </span>
          )}
        </div>
      </div>
    </div>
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
    <button
      type="button"
      onClick={() => onToggle(column)}
      className="inline-flex items-center gap-1 border-0 bg-transparent p-0 cursor-pointer text-[12px] font-semibold"
      style={{ color: active ? 'var(--mf-ink)' : 'var(--mf-muted)' }}
    >
      <span>{label}</span>
      <Icon size={12} style={{ opacity: active ? 1 : 0.45 }} />
    </button>
  )
}

export function FilesPage({
  device,
  session,
  splitActive = false,
  canSplit = false,
  onToggleSplit,
}: {
  device: Device
  session: Session
  splitActive?: boolean
  canSplit?: boolean
  onToggleSplit?: () => void
}) {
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
  const debouncedFilter = useDebouncedValue(filterText, 250)
  const [sortBy, setSortBy] = useState<SortKey>('name')
  const [sortDesc, setSortDesc] = useState(false)
  const [overwriteUpload, setOverwriteUpload] = useState(false)

  const [selected, setSelected] = useState<string[]>([])
  const [clipboard, setClipboard] = useState<ClipboardState | null>(null)
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null)
  const [rowMenu, setRowMenu] = useState<RowMenuState | null>(null)
  const [createMenuAnchor, setCreateMenuAnchor] = useState<MenuAnchor | null>(null)
  const [dialog, setDialog] = useState<InputDialog | null>(null)
  const [confirmModal, setConfirmModal] = useState<ConfirmDialogState | null>(null)
  const [doc, setDoc] = useState<TextDocument | null>(null)
  const [busy, setBusy] = useState('')
  const [transfer, setTransfer] = useState<TransferProgress | null>(null)
  const [dropTarget, setDropTarget] = useState<string | null>(null)

  const active = useRef<AbortController | null>(null)
  const folderInput = useRef<HTMLInputElement>(null)
  const uploadDir = useRef('')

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
    const release = registerGuard(next => {
      if ((next.kind === 'device_terminal' || next.kind === 'device_files') && next.deviceId === device.id) {
        return true
      }
      return window.confirm(busy ? '文件操作尚未完成，确定离开？' : '有未保存的编辑，确定离开？')
    })
    return () => { release(); window.removeEventListener('beforeunload', warn) }
  }, [registerGuard, device.id, busy, dirty])
  useEffect(() => {
    if (listing.data && offset && offset >= total) setOffset(Math.max(0, offset - pageSize))
  }, [listing.data, total, offset])
  useEffect(() => {
    if (!online) {
      setContextMenu(null)
      setRowMenu(null)
      setCreateMenuAnchor(null)
    }
  }, [online])

  function closeAllMenus() {
    setContextMenu(null)
    setRowMenu(null)
    setCreateMenuAnchor(null)
  }

  function go(path: string, index?: number) {
    if (busy) return
    closeAllMenus()
    setSelected([])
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
    setConfirmModal({
      title: '永久删除',
      body: `确定从「${device.name}」永久删除 ${pathLabel}？此操作无法撤销。`,
      confirmLabel: '永久删除',
      cancelLabel: '取消',
      danger: true,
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
    if (dialog || doc || confirmModal) return '请先关闭弹窗'
    if (!listing.isSuccess) return '请先打开可用目录'
    if (!destination) return '请拖到目标磁盘上'
    return ''
  }

  function dragOver(event: DragEvent) {
    if (!event.dataTransfer.types.includes('Files')) return
    event.preventDefault()
    const destination = destinationAt(event)
    event.dataTransfer.dropEffect = dropError(destination) ? 'none' : 'copy'
    closeAllMenus()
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

  function toggleCheckbox(entry: FileEntry, checked: boolean) {
    if (entry.kind === 'drive') return
    setSelected(prev => checked
      ? (prev.includes(entry.name) ? prev : [...prev, entry.name])
      : prev.filter(n => n !== entry.name))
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
    setRowMenu(null)
    setCreateMenuAnchor(null)
    if (entry && !selectedSet.has(entry.name)) {
      setSelected([entry.name])
    }
    setContextMenu({ x, y, entry })
  }

  function closeText() {
    if (busy) return
    if (!dirty) {
      setDoc(null)
      return
    }
    setConfirmModal({
      title: '放弃未保存的修改',
      body: '当前文件有未保存的修改，确定关闭并放弃这些改动？',
      confirmLabel: '放弃修改',
      cancelLabel: '继续编辑',
      danger: true,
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
    <button
      type="button"
      className="mf-icon-btn sm ghost"
      title={label}
      aria-label={label}
      onClick={action}
      disabled={disabled || !!busy}
    >
      <Icon size={16} />
    </button>
  )

  const canWriteHere = Boolean(online && dir && listing.isSuccess && !busy)

  const createMenuItems: MenuAction[] = [
    { label: '新建文件', icon: FilePlus, action: () => openNewFileDialog(dir) },
    { label: '新建文件夹', icon: FolderPlus, action: () => openNewFolderDialog(dir) },
  ]

  return (
    <div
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
        <div className="gh-files-drop" role="status">
          <div className="flex items-center gap-2 flex-nowrap">
            <Upload size={17} className="shrink-0" style={{ color: 'var(--mf-accent)' }} />
            <span
              className="text-[13px] font-semibold overflow-hidden text-ellipsis whitespace-nowrap"
              style={{ direction: 'rtl', textAlign: 'left' }}
            >
              <span style={{ unicodeBidi: 'plaintext' }}>
                {dropError(dropTarget) || `松开即可上传到 ${dropTarget}${overwriteUpload ? '（覆盖同名）' : ''}`}
              </span>
            </span>
          </div>
        </div>
      )}

      {/* 导航与路径栏 */}
      <div className="flex items-center gap-1.5 px-3 pt-2 pb-1.5 flex-nowrap shrink-0">
        {navBtn('后退', ArrowLeft, () => go(history.paths[history.index - 1], history.index - 1), history.index === 0)}
        {navBtn('前进', ArrowRight, () => go(history.paths[history.index + 1], history.index + 1), history.index === history.paths.length - 1)}
        {navBtn('上一级', ArrowUp, () => go(parent(dir)), dir === root)}
        {navBtn(windows ? '所有磁盘' : '根目录', Home, () => go(root))}
        <div className="flex-1 min-w-[64px]">
          <MfInput
            className="!min-h-[30px] !py-1 !text-[12.5px]"
            aria-label="文件路径"
            placeholder={windows ? '此电脑 · 所有磁盘' : '/'}
            value={address}
            onChange={event => setAddress(event.currentTarget.value)}
            onKeyDown={event => {
              if (event.key === 'Enter') goAddress()
              if (event.key === 'Escape') setAddress(dir)
            }}
          />
        </div>
        {navBtn('刷新', RefreshCw, () => void listing.refetch(), !online || listing.isFetching)}
        {canSplit && onToggleSplit && (
          <MfButton
            size="xs"
            variant={splitActive ? 'primary' : 'default'}
            leftIcon={<Terminal size={13} />}
            disabled={!online && !splitActive}
            onClick={onToggleSplit}
            className="shrink-0"
          >
            {splitActive ? '退出分屏' : '分屏终端'}
          </MfButton>
        )}
      </div>

      {/* 工具操作栏 + 目录内筛选 */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 px-3 pb-2 shrink-0 border-b"
        style={{ borderColor: 'var(--mf-border)' }}
      >
        <div className="flex flex-wrap items-center gap-2">
          <MfButton
            size="xs"
            variant="accent"
            leftIcon={<Upload size={14} />}
            disabled={!canWriteHere}
            onClick={() => chooseUpload(dir, false)}
          >
            上传文件
          </MfButton>
          <MfButton
            size="xs"
            variant="default"
            leftIcon={<FolderUp size={14} />}
            disabled={!canWriteHere}
            onClick={() => chooseUpload(dir, true)}
          >
            上传文件夹
          </MfButton>
          <MfButton
            size="xs"
            variant="default"
            leftIcon={<Plus size={14} />}
            disabled={!canWriteHere}
            data-files-menu-trigger="create"
            onClick={event => {
              const rect = event.currentTarget.getBoundingClientRect()
              setContextMenu(null)
              setRowMenu(null)
              setCreateMenuAnchor(prev => prev ? null : { x: rect.left, y: rect.bottom + 4 })
            }}
          >
            新建
          </MfButton>
          <div className="inline-flex items-center gap-1.5 pl-0.5">
            <MfSwitch
              checked={overwriteUpload}
              onChange={setOverwriteUpload}
              disabled={!!busy}
              ariaLabel="覆盖同名"
            />
            <span
              className="text-[12px] select-none cursor-pointer"
              style={{ color: 'var(--mf-ink)', opacity: busy ? 0.55 : 1 }}
              onClick={() => !busy && setOverwriteUpload(prev => !prev)}
            >
              覆盖同名
            </span>
          </div>
        </div>

        <div className="w-full sm:w-[220px]">
          <MfInput
            className="!min-h-[30px] !py-1 !text-[12.5px]"
            aria-label="筛选当前目录"
            placeholder="筛选当前目录..."
            leftIcon={<Search size={14} />}
            rightSection={filterText ? (
              <button
                type="button"
                className="mf-icon-btn sm ghost !w-5 !h-5"
                aria-label="清除筛选"
                onClick={() => setFilterText('')}
              >
                <X size={12} />
              </button>
            ) : undefined}
            value={filterText}
            onChange={event => setFilterText(event.currentTarget.value)}
            disabled={!online || !dir}
          />
        </div>
      </div>

      {/* 剪贴板条 */}
      {clipboard && (
        <div
          className="flex items-center gap-2 flex-nowrap px-3 py-1.5 shrink-0 border-b"
          style={{
            background: 'var(--mf-info-bg)',
            borderColor: 'var(--mf-border)',
          }}
        >
          <span className="text-[12px] flex-1 truncate" style={{ color: 'var(--mf-info-fg)' }}>
            待{clipboard.op === 'copy' ? '复制' : '移动'}
            {clipboard.items.length === 1
              ? `「${clipboard.items[0].name}」`
              : ` ${clipboard.items.length} 个项目`}
            ，切换到目标目录后点击粘贴
          </span>
          <MfButton
            size="xs"
            variant="primary"
            leftIcon={<ClipboardPaste size={13} />}
            onClick={() => paste(dir)}
            disabled={!canWriteHere}
          >
            粘贴到此目录
          </MfButton>
          {navBtn('清空剪贴板', X, () => setClipboard(null))}
        </div>
      )}

      {/* 批量操作栏 */}
      {selectedEntries.length > 0 && dir && (
        <div
          className="flex flex-wrap items-center gap-2 px-3 py-1.5 shrink-0 border-b"
          style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
        >
          <MfBadge size="sm" tone="info">{selectedEntries.length} 项已选</MfBadge>
          <MfButton
            size="xs"
            variant="accent"
            leftIcon={<Download size={13} />}
            disabled={!!busy || !selectedEntries.some(i => i.kind === 'file' || i.kind === 'dir')}
            onClick={() => downloadEntries(selectedEntries)}
          >
            下载
          </MfButton>
          <MfButton
            size="xs"
            variant="default"
            leftIcon={<Copy size={13} />}
            disabled={!!busy || !selectedEntries.every(i => i.kind === 'file' || i.kind === 'dir')}
            onClick={() => stageClipboard('copy', selectedEntries)}
          >
            复制
          </MfButton>
          <MfButton
            size="xs"
            variant="default"
            leftIcon={<Scissors size={13} />}
            disabled={!!busy}
            onClick={() => stageClipboard('move', selectedEntries)}
          >
            移动
          </MfButton>
          <MfButton
            size="xs"
            variant="danger"
            leftIcon={<Trash2 size={13} />}
            disabled={!!busy}
            onClick={() => confirmDelete(selectedEntries)}
          >
            删除
          </MfButton>
          <MfButton size="xs" variant="ghost" onClick={() => setSelected([])}>
            取消选择
          </MfButton>
        </div>
      )}

      {/* 文件与文件夹上传隐藏选择器 */}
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

      {/* 文件列表主体 */}
      <div
        className="flex-1 min-h-0 overflow-auto"
        onContextMenu={event => {
          event.preventDefault()
          showContextMenu(event.clientX, event.clientY)
        }}
      >
        {!online ? (
          <div className="flex items-center justify-center h-[240px]">
            <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>设备离线或不可用</span>
          </div>
        ) : listing.isPending ? (
          <div className="flex items-center justify-center h-[240px]">
            <MfSpinner size={20} />
          </div>
        ) : listing.isError ? (
          <div className="flex items-center justify-center h-[240px] px-4 text-center">
            <span className="text-[13px]" style={{ color: 'var(--mf-danger-fg)' }}>{message(listing.error)}</span>
          </div>
        ) : (
          <>
            <table className="mf-table gh-files-table table-fixed">
              <thead>
                <tr>
                  <th style={{ width: 36 }}>
                    {dir && (
                      <MfCheckbox
                        ariaLabel="全选当前页"
                        checked={allSelected}
                        indeterminate={someSelected}
                        disabled={selectableEntries.length === 0 || !!busy}
                        onChange={checked => {
                          if (checked) setSelected(selectableEntries.map(i => i.name))
                          else setSelected([])
                        }}
                      />
                    )}
                  </th>
                  <th>
                    <SortHeader label="名称" column="name" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </th>
                  <th className="hidden sm:table-cell" style={{ width: 84 }}>
                    <SortHeader label="类型" column="kind" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </th>
                  <th style={{ width: 105 }}>
                    <SortHeader label="大小" column="size" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </th>
                  <th className="hidden sm:table-cell" style={{ width: 175 }}>
                    <SortHeader label="修改时间" column="modified" sortBy={sortBy} sortDesc={sortDesc} onToggle={toggleSort} />
                  </th>
                  <th style={{ width: 42 }} />
                </tr>
              </thead>
              <tbody>
                {entries.map(entry => {
                  const Icon = icons[entry.kind]
                  const target = entry.kind === 'dir' || entry.kind === 'drive' ? join(dir, entry.name) : undefined
                  const isSelected = selectedSet.has(entry.name)
                  const isDropActive = Boolean(target && target === dropTarget && !dropError(dropTarget))
                  return (
                    <tr
                      key={entry.name}
                      data-selected={isSelected ? 'true' : undefined}
                      data-drop-path={target}
                      data-drop-active={isDropActive ? 'true' : undefined}
                      tabIndex={0}
                      style={{ cursor: 'default', userSelect: 'none' }}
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
                      <td onClick={event => event.stopPropagation()}>
                        {entry.kind !== 'drive' && (
                          <MfCheckbox
                            ariaLabel={`选择 ${entry.name}`}
                            checked={isSelected}
                            disabled={!!busy}
                            onChange={checked => toggleCheckbox(entry, checked)}
                          />
                        )}
                      </td>
                      <td style={{ maxWidth: 0 }}>
                        <div className="flex items-center gap-2 flex-nowrap min-w-0">
                          <Icon
                            size={16}
                            className="shrink-0"
                            style={{ color: entry.kind === 'dir' ? 'var(--mf-warn)' : 'var(--mf-accent)' }}
                          />
                          <span
                            className="text-[13px] truncate gh-files-name-text"
                            title={entry.name}
                            style={{ color: 'var(--mf-ink)' }}
                          >
                            {entry.name}
                          </span>
                        </div>
                      </td>
                      <td className="hidden sm:table-cell" style={{ color: 'var(--mf-muted)' }}>
                        {kinds[entry.kind]}
                      </td>
                      <td className="tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                        {entry.kind === 'file' ? fileSize(entry.size) : '—'}
                      </td>
                      <td className="hidden sm:table-cell tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                        {entry.modified ? new Date(entry.modified).toLocaleString() : '—'}
                      </td>
                      <td onClick={event => event.stopPropagation()}>
                        <button
                          type="button"
                          className="mf-icon-btn sm ghost"
                          aria-label="更多操作"
                          disabled={!!busy}
                          data-files-menu-trigger="row"
                          onClick={event => {
                            const rect = event.currentTarget.getBoundingClientRect()
                            setContextMenu(null)
                            setCreateMenuAnchor(null)
                            setRowMenu(prev =>
                              prev?.entry.name === entry.name
                                ? null
                                : { anchor: { x: rect.right, y: rect.bottom + 4, alignRight: true }, entry },
                            )
                          }}
                        >
                          <Ellipsis size={16} />
                        </button>
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
            {!total && (
              <div className="flex items-center justify-center h-[180px] px-4 text-center">
                <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>
                  {debouncedFilter ? '没有匹配筛选条件的项目' : dir ? '拖入文件或文件夹上传，也可右键或点击上方工具栏操作' : '未发现磁盘'}
                </span>
              </div>
            )}
          </>
        )}
      </div>

      {/* 传输进度条 */}
      {transfer && !doc && <TransferPanel transfer={transfer} onCancel={busy ? cancelActive : undefined} />}

      {/* 底栏 */}
      <div
        className="flex items-center gap-2 flex-nowrap px-3 py-1.5 shrink-0 border-t"
        style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
      >
        <MfBadge size="sm" tone="muted">{device.ssh_managed ? 'SFTP' : 'Agent'}</MfBadge>
        {(busy || listing.isFetching) && <MfSpinner size={13} />}
        <span className="text-[12px] flex-1 truncate" style={{ color: 'var(--mf-muted)' }}>
          {busy || `${total} 项 · 双击打开，右键操作，支持多选与拖入上传`}
        </span>
        {total > pageSize && (
          <>
            {navBtn('上一页', ChevronLeft, () => setOffset(offset - pageSize), offset === 0)}
            <span className="text-[12px] tabular-nums" style={{ color: 'var(--mf-ink)' }}>
              {offset / pageSize + 1} / {Math.ceil(total / pageSize)}
            </span>
            {navBtn('下一页', ChevronRight, () => setOffset(offset + pageSize), offset + pageSize >= total)}
          </>
        )}
      </div>

      {/* 工具栏「新建」下拉菜单 */}
      <FloatingMenu
        anchor={createMenuAnchor}
        items={createMenuItems}
        onClose={() => setCreateMenuAnchor(null)}
      />

      {/* 行操作下拉菜单 */}
      <FloatingMenu
        anchor={rowMenu?.anchor ?? null}
        items={rowMenu ? buildActions(rowMenu.entry) : []}
        onClose={() => setRowMenu(null)}
      />

      {/* 右键菜单 */}
      <FloatingMenu
        anchor={contextMenu ? { x: contextMenu.x, y: contextMenu.y } : null}
        items={contextMenu ? buildActions(contextMenu.entry) : []}
        onClose={() => setContextMenu(null)}
      />

      {/* 确认弹窗（删除 / 放弃未保存修改） */}
      <MfModal
        opened={!!confirmModal}
        onClose={() => setConfirmModal(null)}
        title={confirmModal?.title}
        size="sm"
      >
        {confirmModal && (
          <div className="flex flex-col gap-4">
            <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)', overflowWrap: 'anywhere' }}>
              {confirmModal.body}
            </p>
            <div className="flex items-center justify-end gap-2">
              <MfButton variant="default" onClick={() => setConfirmModal(null)}>
                {confirmModal.cancelLabel}
              </MfButton>
              <MfButton
                variant={confirmModal.danger ? 'danger-solid' : 'primary'}
                onClick={() => {
                  const fn = confirmModal.onConfirm
                  setConfirmModal(null)
                  fn()
                }}
              >
                {confirmModal.confirmLabel}
              </MfButton>
            </div>
          </div>
        )}
      </MfModal>

      {/* 输入类弹窗（重命名 / 新建文件 / 新建文件夹 / 同目录复制副本名） */}
      <MfModal opened={!!dialog} onClose={() => !busy && setDialog(null)} title={dialog?.title} size="sm">
        {dialog && (
          <form
            className="flex flex-col gap-4"
            onSubmit={event => {
              event.preventDefault()
              void run(dialog.title, signal => dialog.confirm(dialog.name.trim(), signal), { refresh: true })
            }}
          >
            <MfInput
              label={dialog.prompt}
              required
              autoFocus
              value={dialog.name}
              disabled={!!busy}
              onChange={event => setDialog({ ...dialog, name: event.currentTarget.value })}
            />
            <div className="flex items-center justify-end gap-2">
              <MfButton variant="default" disabled={!!busy} onClick={() => setDialog(null)}>取消</MfButton>
              <MfButton type="submit" variant="primary" loading={!!busy} disabled={!online || !dialog.name.trim()}>
                {dialog.confirmLabel ?? '确定'}
              </MfButton>
            </div>
          </form>
        )}
      </MfModal>

      {/* 代码高亮文本编辑器弹窗（Ctrl+S 保存不关闭） */}
      <MfModal opened={!!doc} onClose={closeText} size="xl" title="文本编辑器">
        {doc && (
          <div
            className="flex flex-col gap-3"
            onKeyDownCapture={event => {
              if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
                event.preventDefault()
                event.stopPropagation()
                if (!event.nativeEvent.isComposing && !event.repeat) saveText()
              }
            }}
          >
            <Suspense fallback={<div className="flex items-center justify-center h-[58vh]"><MfSpinner size={20} /></div>}>
              <FileCodeEditor key={doc.path} doc={doc} setDoc={setDoc} readOnly={!!busy} />
            </Suspense>
            {transfer && <TransferPanel transfer={transfer} onCancel={busy ? cancelActive : undefined} />}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 flex-wrap">
                <MfBadge size="sm" tone={doc.encoding === 'gb18030' ? 'warn' : 'muted'}>
                  {doc.encoding.toUpperCase()}{doc.bom ? ' BOM' : ''}
                </MfBadge>
                <MfBadge size="sm" tone="muted">
                  {doc.breaks !== null ? '混合换行' : doc.eol === '\r\n' ? 'CRLF' : doc.eol === '\r' ? 'CR' : 'LF'}
                </MfBadge>
                {dirty && <MfBadge size="sm" tone="warn" dot>未保存</MfBadge>}
              </div>
              <div className="flex items-center gap-2">
                <MfButton variant="default" onClick={closeText} disabled={!!busy}>关闭</MfButton>
                <MfButton
                  variant="primary"
                  leftIcon={<Check size={15} />}
                  disabled={!dirty || !online}
                  loading={!!busy}
                  title="保存 (Ctrl+S / ⌘S)"
                  onClick={saveText}
                >
                  保存
                </MfButton>
              </div>
            </div>
          </div>
        )}
      </MfModal>
    </div>
  )
}
