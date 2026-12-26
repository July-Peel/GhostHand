import type { UploadItem } from './files'

// DataTransfer is readable only during the drop event. Capture all roots
// synchronously before awaiting the first directory or file callback.
export async function droppedItems(data: DataTransfer, signal: AbortSignal): Promise<UploadItem[]> {
  const roots = Array.from(data.items ?? []).filter(item => item.kind === 'file').map(item => ({
    entry: item.webkitGetAsEntry?.(),
    file: item.getAsFile(),
  }))
  if (!roots.length) return Array.from(data.files, file => ({ relative: file.webkitRelativePath || file.name, file }))

  const result: UploadItem[] = []
  async function collect(entry: FileSystemEntry, prefix: string): Promise<void> {
    signal.throwIfAborted()
    const relative = prefix + entry.name
    if (entry.isFile) {
      const file = await new Promise<File>((resolve, reject) => (entry as FileSystemFileEntry).file(resolve, reject))
      result.push({ relative, file })
    } else if (entry.isDirectory) {
      result.push({ relative })
      const reader = (entry as FileSystemDirectoryEntry).createReader()
      // Chromium returns large directories in multiple batches.
      while (true) {
        signal.throwIfAborted()
        const entries = await new Promise<FileSystemEntry[]>((resolve, reject) => reader.readEntries(resolve, reject))
        if (!entries.length) break
        for (const child of entries) await collect(child, relative + '/')
      }
    } else throw new Error('无法读取拖入的项目。')
  }
  for (const { entry, file } of roots) {
    if (entry) await collect(entry, '')
    else if (file) result.push({ relative: file.webkitRelativePath || file.name, file })
    else throw new Error('浏览器无法读取该项目，请使用右键菜单上传。')
  }
  return result
}
