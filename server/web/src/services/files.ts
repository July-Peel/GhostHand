import { post, request } from '../api'

export type Version = { size: number; modified: number }
export type FileEntry = Version & { name: string; kind: 'drive' | 'dir' | 'file' | 'link' | 'other' }
export type SortKey = 'name' | 'kind' | 'size' | 'modified'
export type ListOptions = { query?: string; sortBy?: SortKey; sortDesc?: boolean }
type Listing = { entries: FileEntry[]; total: number }
type Operation = 'list' | 'read' | 'write' | 'commit' | 'cancel' | 'rename' | 'copy' | 'move' | 'delete' | 'mkdir'
export type UploadItem = { relative: string; file?: File }
export type TransferProgress = {
  direction: '上传' | '下载'
  phase: '扫描' | '传输' | '提交' | '打包' | '完成'
  path: string
  bytes: number
  total: number
  index: number
  count: number
}
type Progress = (value: TransferProgress) => void

// Count payload bytes only after the device acknowledges a write or the
// browser validates a read. File boundaries never reset the batch progress.
class Transfer {
  private status: TransferProgress

  constructor(direction: TransferProgress['direction'], private notify: Progress) {
    this.status = { direction, path: '', phase: '扫描', bytes: 0, total: 0, index: 0, count: 0 }
  }

  include(size: number) {
    this.status.total += size
    this.status.count++
  }

  report(phase: TransferProgress['phase'], path = this.status.path) {
    this.status.phase = phase
    this.status.path = path
    this.notify({ ...this.status })
  }

  begin(path: string) {
    this.status.index++
    this.report('传输', path)
  }

  advance(bytes: number) {
    this.status.bytes += bytes
    this.report('传输')
  }
}
const chunkSize = 256 * 1024
export const pageSize = 256
const textLimit = 2 * 1024 * 1024
const archiveLimit = 512 * 1024 * 1024

// CodeMirror represents every line break as one LF. For mixed files keep
// one character per separator, so edits can preserve each untouched boundary.
export function breakCode(eol: string) {
  return eol === '\r\n' ? 'C' : eol === '\r' ? 'R' : 'L'
}

function serializedText(doc: TextDocument) {
  if (/[\uD800-\uDFFF]/u.test(doc.text)) throw new Error('文本包含不完整的 Unicode 字符，无法无损保存。')
  const { breaks } = doc
  let index = 0
  const text = breaks === null ? doc.text.replace(/\n/g, doc.eol) : doc.text.replace(/\n/g, () => {
    const code = breaks[index++]
    return code === 'C' ? '\r\n' : code === 'R' ? '\r' : '\n'
  })
  if (breaks !== null && index !== breaks.length) throw new Error('换行记录与文本不一致，已停止保存。')
  return (doc.bom ? '\ufeff' : '') + text
}

export function join(dir: string, name: string) {
  if (!dir && /^[a-z]:$/i.test(name)) return name + '/'
  if (!dir || !name || name === '.' || name === '..' || /[\/\0]/.test(name)) throw new Error('文件名无效。')
  return dir.replace(/\/$/, '') + '/' + name
}

export function parent(path: string) {
  if (!path || /^[a-z]:\/$/i.test(path)) return ''
  const index = path.lastIndexOf('/')
  return path.slice(0, index === 0 || (index === 2 && path[1] === ':') ? index + 1 : index)
}

export function fileSize(bytes: number) {
  const scale = Math.min(4, Math.floor(Math.log(Math.max(1, bytes)) / Math.log(1024)))
  return (bytes / (1024 ** scale)).toFixed(scale ? 1 : 0) + ' ' + ['B', 'KB', 'MB', 'GB', 'TB'][scale]
}

function encode(bytes: Uint8Array) {
  let binary = ''
  for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i, i + 8192))
  return btoa(binary)
}

export class DeviceFiles {
  constructor(private device: string, private csrf: string) {}

  private call<T>(op: Operation, path: string, args: object, signal?: AbortSignal) {
    return request<T>('/api/devices/' + encodeURIComponent(this.device) + '/files',
      { ...post({ op, path, ...args }, this.csrf), signal })
  }

  list(path: string, offset: number, signal: AbortSignal, options?: ListOptions) {
    const args: Record<string, unknown> = { offset }
    const query = options?.query?.trim()
    if (query) args.query = query
    if (options?.sortBy && options.sortBy !== 'name') args.sort_by = options.sortBy
    if (options?.sortDesc) args.sort_desc = true
    return this.call<Listing>('list', path, args, signal)
  }

  change(op: 'rename' | 'copy' | 'move' | 'delete' | 'mkdir', path: string, signal: AbortSignal, destination = '') {
    return this.call(op, path, { destination }, signal)
  }

  async createFile(path: string, signal: AbortSignal): Promise<Version> {
    const transfer = Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('')
    try {
      await this.call('write', path, { data: '', offset: 0, transfer }, signal)
      const committed = await this.call<Partial<Version>>('commit', path, { offset: 0, transfer }, signal)
      return {
        size: typeof committed?.size === 'number' ? committed.size : 0,
        modified: typeof committed?.modified === 'number' ? committed.modified : Date.now(),
      }
    } catch (error) {
      void this.call('cancel', path, { transfer }).catch(() => {})
      throw error
    }
  }

  private async upload(
    path: string,
    file: Blob,
    signal: AbortSignal,
    batch: Transfer,
    expected?: Version,
    overwrite = false,
  ): Promise<Version> {
    batch.begin(path)
    const transfer = Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('')
    let offset = 0
    try {
      do {
        const bytes = new Uint8Array(await file.slice(offset, offset + chunkSize).arrayBuffer())
        await this.call('write', path, {
          data: encode(bytes),
          offset,
          transfer,
          expected,
          ...(overwrite ? { overwrite: true } : {}),
        }, signal)
        offset += bytes.length
        batch.advance(bytes.length)
      } while (offset < file.size)
      batch.report('提交')
      const committed = await this.call<Partial<Version>>('commit', path, {
        offset,
        transfer,
        expected,
        ...(overwrite ? { overwrite: true } : {}),
      }, signal)
      return {
        size: typeof committed?.size === 'number' ? committed.size : file.size,
        modified: typeof committed?.modified === 'number' ? committed.modified : Date.now(),
      }
    } catch (error) {
      // Only remove this transfer's staging file. Never replay a failed commit.
      void this.call('cancel', path, { transfer }).catch(() => {})
      throw error
    }
  }

  async uploadTree(dir: string, items: UploadItem[], signal: AbortSignal, progress: Progress, overwrite = false) {
    if (!items.length) throw new Error('没有可上传的文件。')
    const batch = new Transfer('上传', progress)
    for (const { file } of items) if (file) batch.include(file.size)
    batch.report('扫描', dir)
    const created = new Set<string>()
    for (const { relative, file } of items) {
      signal.throwIfAborted()
      let target = dir
      const names = relative.split('/')
      for (const part of file ? names.slice(0, -1) : names) {
        target = join(target, part)
        if (!created.has(target)) {
          try {
            await this.change('mkdir', target, signal)
          } catch (error) {
            if (!overwrite) throw error
            // 覆盖模式下如果目标已是目录则复用，若不是目录则 list 会抛出明确错误。
            await this.list(target, 0, signal)
          }
          created.add(target)
        }
      }
      if (file) await this.upload(join(target, names.at(-1)!), file, signal, batch, undefined, overwrite)
    }
    batch.report('完成', items.length === 1 ? undefined : dir)
  }

  private async download(path: string, entry: Version, signal: AbortSignal, batch: Transfer) {
    batch.begin(path)
    const expected = { size: entry.size, modified: entry.modified }
    const parts: BlobPart[] = []
    let offset = 0
    do {
      const result = await this.call<Version & { data: string }>('read', path, { offset, expected }, signal)
      const bytes = Uint8Array.from(atob(result.data), c => c.charCodeAt(0))
      if (result.size !== expected.size || result.modified !== expected.modified ||
          offset + bytes.length > entry.size || (!bytes.length && offset < entry.size)) throw new Error('文件读取不完整或已更改。')
      parts.push(bytes)
      offset += bytes.length
      batch.advance(bytes.length)
    } while (offset < entry.size)
    return new Blob(parts, { type: 'application/octet-stream' })
  }

  async openText(path: string, entry: FileEntry, signal: AbortSignal, progress: Progress) {
    if (entry.size > textLimit) throw new Error('文本编辑支持最大 2 MB 的文件，请下载后查看。')
    const batch = new Transfer('下载', progress)
    batch.include(entry.size)
    const blob = await this.download(path, entry, signal, batch)
    const raw = new Uint8Array(await blob.arrayBuffer())
    let encoding: 'utf-8' | 'utf-16le' | 'utf-16be' | 'gb18030' = raw[0] === 255 && raw[1] === 254 ? 'utf-16le'
      : raw[0] === 254 && raw[1] === 255 ? 'utf-16be' : 'utf-8'
    let content: string
    try {
      content = new TextDecoder(encoding, { fatal: true }).decode(raw)
      if (content.includes('\0')) throw new Error()
    } catch {
      if (encoding === 'utf-8' && !raw.includes(0)) {
        try {
          content = new TextDecoder('gb18030', { fatal: true }).decode(raw)
          if (content.includes('\0')) throw new Error()
          encoding = 'gb18030'
        } catch {
          throw new Error('仅支持 UTF-8、GBK/GB18030 或带 BOM 的 UTF-16 文本，请下载后查看。')
        }
      } else {
        throw new Error('仅支持 UTF-8、GBK/GB18030 或带 BOM 的 UTF-16 文本，请下载后查看。')
      }
    }
    const bom = encoding === 'utf-16le' || encoding === 'utf-16be'
      || (encoding === 'utf-8' && raw[0] === 239 && raw[1] === 187 && raw[2] === 191)
    const eol = content.match(/\r\n?|\n/)?.[0] ?? '\n'
    const text = content.replace(/\r\n?/g, '\n')
    const breaks = text.replace(/\n/g, eol) === content ? null
      : (content.match(/\r\n?|\n/g) ?? []).map(breakCode).join('')
    return {
      path,
      text,
      original: text,
      encoding,
      bom,
      eol,
      originalEol: eol,
      breaks,
      originalBreaks: breaks,
      expected: { size: entry.size, modified: entry.modified },
    }
  }

  async saveText(doc: TextDocument, signal: AbortSignal, progress: Progress): Promise<Version> {
    const content = serializedText(doc)
    let blob: Blob
    if (doc.encoding === 'utf-8' || doc.encoding === 'gb18030') blob = new Blob([content])
    else {
      const buffer = new ArrayBuffer(content.length * 2)
      const view = new DataView(buffer)
      for (let i = 0; i < content.length; i++) view.setUint16(i * 2, content.charCodeAt(i), doc.encoding === 'utf-16le')
      blob = new Blob([buffer])
    }
    if (blob.size > textLimit) throw new Error('保存内容超过 2 MB。')
    const batch = new Transfer('上传', progress)
    batch.include(blob.size)
    return this.upload(doc.path, blob, signal, batch, doc.expected)
  }

  async saveDownload(path: string, entry: FileEntry, signal: AbortSignal, progress: Progress): Promise<{ skipped: number }> {
    const folder = entry.kind === 'dir'
    const batch = new Transfer('下载', progress)
    if (!folder) batch.include(entry.size)
    let skipped = 0
    let blob: Blob
    if (folder) {
      const result = await this.archive([{ path, entry, relative: entry.name }], signal, batch)
      blob = result.blob
      skipped = result.skipped
    } else {
      blob = await this.download(path, entry, signal, batch)
    }
    signal.throwIfAborted()
    triggerBrowserDownload(blob, entry.name + (folder ? '.tar' : ''))
    batch.report('完成', path)
    return { skipped }
  }

  async saveDownloadMany(dir: string, entries: FileEntry[], signal: AbortSignal, progress: Progress): Promise<{ skipped: number }> {
    const downloadable = entries.filter(item => item.kind === 'file' || item.kind === 'dir')
    if (!downloadable.length) throw new Error('所选项目中没有可下载的文件或文件夹。')
    if (downloadable.length === 1) {
      const only = downloadable[0]
      return this.saveDownload(join(dir, only.name), only, signal, progress)
    }
    const batch = new Transfer('下载', progress)
    const roots = downloadable.map(entry => ({ path: join(dir, entry.name), entry, relative: entry.name }))
    const { blob, skipped } = await this.archive(roots, signal, batch)
    signal.throwIfAborted()
    const base = dir.split('/').filter(Boolean).at(-1) || 'files'
    triggerBrowserDownload(blob, `${base}-${downloadable.length}项.tar`)
    batch.report('完成', dir)
    return { skipped }
  }

  private async archive(
    roots: Array<{ path: string; entry: FileEntry; relative: string }>,
    signal: AbortSignal,
    batch: Transfer,
  ) {
    const parts: BlobPart[] = []
    const todo = [...roots].reverse()
    const files: typeof roots = []
    let skipped = 0
    let totalBytes = 0
    while (todo.length) {
      const item = todo.pop()!
      const { path, entry, relative } = item
      if (/[\\\0]/.test(entry.name) || /^[A-Za-z]:/.test(entry.name) || ['.', '..'].includes(entry.name)) {
        throw new Error('目录包含不适合打包的路径。')
      }
      if (entry.kind === 'dir') {
        batch.report('扫描', path)
        addTarItem(parts, relative + '/', entry.modified, '5', new Blob())
        let offset = 0
        while (true) {
          const page = await this.list(path, offset, signal)
          for (const child of page.entries) {
            todo.push({ path: join(path, child.name), entry: child, relative: join(relative, child.name) })
          }
          offset += page.entries.length
          if (!page.entries.length || offset >= page.total) break
        }
      } else if (entry.kind === 'file') {
        totalBytes += entry.size
        if (totalBytes > archiveLimit) {
          throw new Error('待打包文件总大小超过 512 MB，请分批或单独下载，避免浏览器内存溢出。')
        }
        files.push(item)
        batch.include(entry.size)
      } else {
        skipped++
      }
    }
    for (const file of files) {
      const data = await this.download(file.path, file.entry, signal, batch)
      addTarItem(parts, file.relative, file.entry.modified, '0', data)
    }
    batch.report('打包', roots[0]?.path ?? '')
    parts.push(new Uint8Array(1024))
    return { blob: new Blob(parts, { type: 'application/x-tar' }), skipped }
  }
}

function triggerBrowserDownload(blob: Blob, filename: string) {
  const link = document.createElement('a')
  link.href = URL.createObjectURL(blob)
  link.download = filename
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(link.href), 60000)
}

export type TextDocument = Awaited<ReturnType<DeviceFiles['openText']>>

// Uncompressed tar, with GNU long names. File bodies remain browser-managed Blobs.
function addTarItem(parts: BlobPart[], name: string, modified: number, kind: string, body: Blob) {
  const encoder = new TextEncoder()
  const header = new Uint8Array(512)
  const put = (at: number, value: string) => header.set(encoder.encode(value), at)
  const octal = (at: number, digits: number, value: number) => {
    const field = value.toString(8)
    if (field.length > digits) throw new Error('文件超出 TAR 格式限制，请单独下载。')
    put(at, field.padStart(digits, '0'))
  }
  if (encoder.encode(name).length > 100) {
    addTarItem(parts, '././@LongLink', modified, 'L', new Blob([name + '\0']))
    name = 'LongName'
  }
  put(0, name)
  octal(100, 7, kind === '5' ? 0o755 : 0o644)
  octal(108, 7, 0)
  octal(116, 7, 0)
  octal(124, 11, body.size)
  octal(136, 11, Math.floor(modified / 1000))
  header.fill(32, 148, 156)
  put(156, kind)
  put(257, 'ustar\0' + '00')
  octal(148, 6, header.reduce((sum, n) => sum + n, 0))
  header[154] = 0
  parts.push(header, body, new Uint8Array((512 - body.size % 512) % 512))
}
