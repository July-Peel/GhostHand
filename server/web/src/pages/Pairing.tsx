import { useRef, useState } from 'react'
import type { DragEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertCircle, Download, RefreshCw, Upload, X } from 'lucide-react'
import { agentAPI, androidInstallerNames, linuxInstallerNames, windowsInstallerNames } from '../agent-api'
import type { AndroidInstallerFile, InstallerFile, LinuxInstallerFile, SSHAuthKind, WindowsInstallerFile } from '../agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from '../api'
import type { Device, Session } from '../api'
import { connections } from '../device-ui'
import { deviceDetailPath, useRouter } from '../app/router'
import {
  MfAlert,
  MfBadge,
  MfButton,
  MfCopyButton,
  MfInput,
  MfModal,
  MfPasswordInput,
  MfProgress,
  MfSelect,
  MfTextarea,
} from '../ui/Primitives'
import { notifications } from '../ui/Toast'

const pairingPlatforms = ['Windows', 'Linux', 'Android', 'SSH'] as const
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }
const windowsInstallerFilesKey = ['pairing', 'windows-files'] as const
const linuxInstallerFilesKey = ['pairing', 'linux-files'] as const
const androidInstallerFilesKey = ['pairing', 'android-files'] as const

function installerUploadKey(kind: 'windows' | 'linux' | 'android', name: string) {
  return `${kind}:${name}`
}

function DropZone({
  label,
  multiple = true,
  onDropFiles,
}: {
  label: string
  multiple?: boolean
  onDropFiles: (files: File[]) => void
}) {
  const inputRef = useRef<HTMLInputElement>(null)
  const [dragging, setDragging] = useState(false)

  function handleDragOver(e: DragEvent<HTMLDivElement>) {
    e.preventDefault()
    setDragging(true)
  }

  function handleDragLeave(e: DragEvent<HTMLDivElement>) {
    if (!(e.relatedTarget instanceof Node) || !e.currentTarget.contains(e.relatedTarget)) {
      setDragging(false)
    }
  }

  function handleDrop(e: DragEvent<HTMLDivElement>) {
    e.preventDefault()
    setDragging(false)
    const files = Array.from(e.dataTransfer.files)
    if (files.length > 0) onDropFiles(multiple ? files : files.slice(0, 1))
  }

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={() => inputRef.current?.click()}
      onKeyDown={e => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault()
          inputRef.current?.click()
        }
      }}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      className="flex cursor-pointer items-center justify-center gap-2 rounded-[12px] border-2 border-dashed px-4 py-6 text-center transition-colors"
      style={{
        borderColor: dragging ? 'var(--mf-accent)' : 'var(--mf-border-strong)',
        background: dragging ? 'var(--mf-info-bg)' : 'var(--mf-card-subtle)',
        color: dragging ? 'var(--mf-info-fg)' : 'var(--mf-muted)',
      }}
    >
      <input
        ref={inputRef}
        type="file"
        multiple={multiple}
        className="hidden"
        onChange={e => {
          const files = e.currentTarget.files ? Array.from(e.currentTarget.files) : []
          e.currentTarget.value = ''
          if (files.length > 0) onDropFiles(files)
        }}
      />
      <Upload size={18} />
      <span className="text-[13px] font-medium">{label}</span>
    </div>
  )
}

function FilePickButton({
  accept,
  label,
  onSelect,
}: {
  accept?: string
  label: string
  onSelect: (file: File) => void
}) {
  const inputRef = useRef<HTMLInputElement>(null)
  return (
    <>
      <input
        ref={inputRef}
        type="file"
        accept={accept}
        className="hidden"
        onChange={e => {
          const file = e.currentTarget.files?.[0]
          e.currentTarget.value = ''
          if (file) onSelect(file)
        }}
      />
      <MfButton size="xs" onClick={() => inputRef.current?.click()}>
        {label}
      </MfButton>
    </>
  )
}

export function PairingPage({ session, devices }: { session: Session; devices: Device[] }) {
  const { navigate } = useRouter()
  const client = useQueryClient()
  const [platform, setPlatform] = useState<typeof pairingPlatforms[number]>('Windows')
  const [uploadError, setUploadError] = useState('')
  const [uploadProgress, setUploadProgress] = useState<Record<string, number>>({})
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({})
  const [rotateConfirmOpen, setRotateConfirmOpen] = useState(false)
  const inFlightRef = useRef<Set<string>>(new Set())

  const pairing = useQuery({ queryKey: ['pairing'], queryFn: ({ signal }) => agentAPI.getPairing(signal), gcTime: 0 })
  const winFiles = useQuery({ queryKey: windowsInstallerFilesKey, queryFn: ({ signal }) => agentAPI.windowsInstallerFiles(signal) })
  const linuxFiles = useQuery({ queryKey: linuxInstallerFilesKey, queryFn: ({ signal }) => agentAPI.linuxInstallerFiles(signal) })
  const androidFiles = useQuery({
    queryKey: androidInstallerFilesKey,
    queryFn: ({ signal }) => agentAPI.androidInstallerFiles(signal),
    enabled: platform === 'Android',
  })

  const rotate = useMutation({
    mutationFn: () => agentAPI.rotatePairingKey(session.csrf_token),
    onSuccess: async data => {
      await client.cancelQueries({ queryKey: ['pairing'], exact: true })
      client.setQueryData(['pairing'], data)
      notifications.show({ message: '接入密钥已重置', color: 'teal' })
    },
  })

  const [sshName, setSSHName] = useState('')
  const [sshGroup, setSSHGroup] = useState('')
  const [sshHost, setSSHHost] = useState('')
  const [sshPort, setSSHPort] = useState<string>('22')
  const [sshUsername, setSSHUsername] = useState('root')
  const [sshAuthKind, setSSHAuthKind] = useState<SSHAuthKind>('password')
  const [sshSecret, setSSHSecret] = useState('')
  const [sshHostAgentID, setSSHHostAgentID] = useState('')

  const hostAgents = devices.filter(d => (d.platform === 'linux' || d.platform === 'windows') && !d.is_demo && !d.revoked && !d.ssh_managed && d.id !== FREE_CHAT_ID)

  const createSSH = useMutation({
    mutationFn: () => {
      const portNum = Number(sshPort)
      return agentAPI.createSSH({
        name: sshName.trim(),
        group: sshGroup.trim(),
        host: sshHost.trim(),
        port: Number.isFinite(portNum) && portNum > 0 ? portNum : 22,
        username: sshUsername.trim(),
        auth_kind: sshAuthKind,
        secret: sshSecret,
        host_agent_id: sshHostAgentID,
      }, session.csrf_token)
    },
    onSuccess: async result => {
      await client.invalidateQueries({ queryKey: devicesKey })
      notifications.show({ message: '已添加 SSH 设备', color: 'teal' })
      navigate(deviceDetailPath(result.device_id))
    },
  })

  async function handleUpload(kind: 'windows' | 'linux' | 'android', name: string, file: File) {
    const key = installerUploadKey(kind, name)
    if (inFlightRef.current.has(key)) return
    inFlightRef.current.add(key)
    setRowErrors(prev => {
      if (!(key in prev)) return prev
      const next = { ...prev }
      delete next[key]
      return next
    })
    setUploadProgress(prev => ({ ...prev, [key]: 0 }))

    const onProgress = (percent: number) => {
      setUploadProgress(prev => (prev[key] === percent ? prev : { ...prev, [key]: percent }))
    }

    try {
      if (kind === 'windows') {
        const savedFile = await agentAPI.uploadWindowsInstallerFile(name as typeof windowsInstallerNames[number], file, session.csrf_token, onProgress)
        await client.cancelQueries({ queryKey: windowsInstallerFilesKey, exact: true })
        client.setQueryData<WindowsInstallerFile[]>(windowsInstallerFilesKey, files =>
          files ? [...files.filter(item => item.name !== name), savedFile] : [savedFile])
        void client.invalidateQueries({ queryKey: windowsInstallerFilesKey, exact: true })
      } else if (kind === 'linux') {
        const savedFile = await agentAPI.uploadLinuxInstallerFile(name as typeof linuxInstallerNames[number], file, session.csrf_token, onProgress)
        await client.cancelQueries({ queryKey: linuxInstallerFilesKey, exact: true })
        client.setQueryData<LinuxInstallerFile[]>(linuxInstallerFilesKey, files =>
          files ? [...files.filter(item => item.name !== name), savedFile] : [savedFile])
        void client.invalidateQueries({ queryKey: linuxInstallerFilesKey, exact: true })
      } else {
        const savedFile = await agentAPI.uploadAndroidInstallerFile(name as typeof androidInstallerNames[number], file, session.csrf_token, onProgress)
        await client.cancelQueries({ queryKey: androidInstallerFilesKey, exact: true })
        client.setQueryData<AndroidInstallerFile[]>(androidInstallerFilesKey, files =>
          files ? [...files.filter(item => item.name !== name), savedFile] : [savedFile])
        void client.invalidateQueries({ queryKey: androidInstallerFilesKey, exact: true })
      }
      notifications.show({ message: `${name} 上传完成`, color: 'teal' })
    } catch (err) {
      setRowErrors(prev => ({ ...prev, [key]: errorText(err) }))
    } finally {
      inFlightRef.current.delete(key)
      setUploadProgress(prev => {
        if (!(key in prev)) return prev
        const next = { ...prev }
        delete next[key]
        return next
      })
    }
  }

  async function handleZoneDrop(kind: 'windows' | 'linux' | 'android', files: File[]) {
    if (files.length === 0) return
    setUploadError('')
    const expected = kind === 'windows'
      ? windowsInstallerNames
      : kind === 'linux'
        ? linuxInstallerNames
        : androidInstallerNames
    const unmatched: string[] = []
    const matchedByName = new Map<string, File>()
    for (const file of files) {
      const targetName = kind === 'linux'
        ? linuxInstallerNames[0]
        : expected.find(name => name.toLowerCase() === file.name.toLowerCase())
      if (!targetName) {
        unmatched.push(file.name)
        continue
      }
      matchedByName.set(targetName, file)
    }
    if (unmatched.length > 0) {
      setUploadError(`未识别文件：${unmatched.join('、')}（需匹配 ${expected.join(' / ')}）`)
    }
    if (matchedByName.size === 0) return
    await Promise.all(
      Array.from(matchedByName.entries(), ([targetName, file]) => handleUpload(kind, targetName, file)),
    )
  }

  function renderInstallerRow<Name extends string>({
    kind,
    name,
    saved,
    statusLoaded,
    accept,
    downloadURL,
  }: {
    kind: 'windows' | 'linux' | 'android'
    name: Name
    saved: InstallerFile<Name> | undefined
    statusLoaded: boolean
    accept?: string
    downloadURL?: string
  }) {
    const key = installerUploadKey(kind, name)
    const pct = uploadProgress[key]
    const uploading = pct !== undefined
    const rowError = rowErrors[key]

    return (
      <div key={name} className="mf-card-subtle !py-2.5 !px-3">
        <div className="flex flex-col gap-1.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 min-w-0">
              <span
                className="text-[13px] font-medium truncate"
                style={{ color: 'var(--mf-ink)', fontFamily: 'var(--mf-mono)' }}
              >
                {name}
              </span>
              <MfBadge size="sm" tone={saved ? 'ok' : 'muted'}>
                {saved ? `${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : statusLoaded ? '未上传' : '—'}
              </MfBadge>
            </div>
            <div className="flex items-center gap-2">
              {saved && downloadURL && (
                <a
                  href={downloadURL}
                  download
                  className="inline-flex items-center gap-1 text-[12px] font-medium hover:underline"
                  style={{ color: 'var(--mf-accent)' }}
                >
                  <Download size={13} />
                  下载
                </a>
              )}
              {uploading ? (
                <MfBadge size="sm" tone="info">{pct === 100 ? '保存中…' : `${pct}%`}</MfBadge>
              ) : (
                <FilePickButton
                  accept={accept}
                  label={saved ? '替换' : '上传'}
                  onSelect={file => { void handleUpload(kind, name, file) }}
                />
              )}
            </div>
          </div>
          {uploading && <MfProgress value={pct} tone="accent" />}
          {rowError && (
            <div className="text-[12px]" style={{ color: 'var(--mf-danger-fg)' }}>{rowError}</div>
          )}
        </div>
      </div>
    )
  }

  const details = pairing.data
  const winReady = winFiles.isSuccess && windowsInstallerNames.every(n => winFiles.data.some(f => f.name === n))
  const linuxReady = linuxFiles.isSuccess && linuxInstallerNames.every(n => linuxFiles.data.some(f => f.name === n))

  return (
    <div className="mx-auto w-full max-w-[920px] px-3 py-4 sm:px-5 sm:py-6">
      <div className="flex flex-col gap-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h2 className="m-0 text-[19px] font-bold" style={{ color: 'var(--mf-ink)' }}>添加设备</h2>
          <div className="mf-tabs overflow-x-auto" role="tablist" aria-label="设备平台">
            {pairingPlatforms.map(name => (
              <button
                key={name}
                type="button"
                role="tab"
                aria-selected={platform === name}
                className={`mf-tab-btn ${platform === name ? 'is-active' : ''}`}
                onClick={() => setPlatform(name)}
              >
                {name}
              </button>
            ))}
          </div>
        </div>

        {uploadError && (
          <MfAlert tone="danger" icon={<AlertCircle size={15} />}>
            <div className="flex items-start justify-between gap-2">
              <span>{uploadError}</span>
              <button
                type="button"
                className="mf-icon-btn sm ghost flex-none"
                aria-label="关闭提示"
                onClick={() => setUploadError('')}
              >
                <X size={14} />
              </button>
            </div>
          </MfAlert>
        )}

        {platform === 'Windows' && (
          <div className="mf-card">
            <div className="flex flex-col gap-3">
              <DropZone
                label="拖拽或点击上传 Windows 安装文件 (.exe)"
                multiple
                onDropFiles={files => void handleZoneDrop('windows', files)}
              />
              <div className="flex flex-col gap-2">
                {windowsInstallerNames.map(name => renderInstallerRow({
                  kind: 'windows',
                  name,
                  saved: winFiles.data?.find(f => f.name === name),
                  statusLoaded: winFiles.isSuccess,
                  accept: '.exe',
                }))}
              </div>
              {winReady && details?.windows_install_command ? (
                <div className="mt-1 flex flex-col gap-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[13px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                      PowerShell 安装命令
                    </span>
                    <MfCopyButton value={details.windows_install_command} size="xs" />
                  </div>
                  <pre
                    className="m-0 overflow-x-auto rounded-[10px] border p-3 text-[12px] leading-relaxed"
                    style={{
                      background: 'var(--mf-card-subtle)',
                      borderColor: 'var(--mf-border)',
                      color: 'var(--mf-ink)',
                      fontFamily: 'var(--mf-mono)',
                    }}
                  >
                    {details.windows_install_command}
                  </pre>
                </div>
              ) : (
                <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
                  上传全部 3 个文件且服务端为 HTTPS 时自动生成安装命令
                </div>
              )}
            </div>
          </div>
        )}

        {platform === 'Linux' && (
          <div className="mf-card">
            <div className="flex flex-col gap-3">
              <DropZone
                label="拖拽或点击上传 Linux ghosthand-core"
                multiple={false}
                onDropFiles={files => void handleZoneDrop('linux', files)}
              />
              <div className="flex flex-col gap-2">
                {linuxInstallerNames.map(name => renderInstallerRow({
                  kind: 'linux',
                  name,
                  saved: linuxFiles.data?.find(f => f.name === name),
                  statusLoaded: linuxFiles.isSuccess,
                }))}
              </div>
              {linuxReady && details?.linux_install_command && (
                <div className="mt-1 flex flex-col gap-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[13px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                      Linux 安装命令
                    </span>
                    <MfCopyButton value={details.linux_install_command} size="xs" />
                  </div>
                  <pre
                    className="m-0 overflow-x-auto rounded-[10px] border p-3 text-[12px] leading-relaxed"
                    style={{
                      background: 'var(--mf-card-subtle)',
                      borderColor: 'var(--mf-border)',
                      color: 'var(--mf-ink)',
                      fontFamily: 'var(--mf-mono)',
                    }}
                  >
                    {details.linux_install_command}
                  </pre>
                </div>
              )}
            </div>
          </div>
        )}

        {platform === 'Android' && (
          <div className="mf-card">
            <div className="flex flex-col gap-4">
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <DropZone
                  label="上传 APK / 模块 ZIP / Core"
                  multiple
                  onDropFiles={files => void handleZoneDrop('android', files)}
                />

                <div className="mf-card-subtle flex items-center">
                  {pairing.isPending || rotate.isPending ? (
                    <div className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>获取二维码…</div>
                  ) : details?.qr_png ? (
                    <div className="flex items-center gap-4 min-w-0">
                      <img
                        src={'data:image/png;base64,' + details.qr_png}
                        alt="Android 接入二维码"
                        className="h-[128px] w-[128px] flex-none rounded-[10px] bg-white p-1"
                      />
                      <div className="flex min-w-0 flex-col gap-1">
                        <div className="text-[13.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>扫码接入</div>
                        <code
                          className="break-all rounded-[6px] px-1.5 py-0.5 text-[11.5px]"
                          style={{
                            background: 'var(--mf-card)',
                            color: 'var(--mf-muted)',
                            fontFamily: 'var(--mf-mono)',
                          }}
                        >
                          {details.server}
                        </code>
                      </div>
                    </div>
                  ) : (
                    <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
                      {details?.server.startsWith('https://') ? '二维码暂不可用' : '需配置 HTTPS 地址以启用扫码'}
                    </div>
                  )}
                </div>
              </div>

              <div className="flex flex-col gap-2">
                {androidInstallerNames.map(name => renderInstallerRow({
                  kind: 'android',
                  name,
                  saved: androidFiles.data?.find(f => f.name === name),
                  statusLoaded: androidFiles.isSuccess,
                  downloadURL: agentAPI.androidInstallerURL(name),
                }))}
              </div>
            </div>
          </div>
        )}

        {platform === 'SSH' && (
          <div className="mf-card">
            <form onSubmit={e => { e.preventDefault(); if (!createSSH.isPending) createSSH.mutate() }}>
              <div className="flex flex-col gap-3">
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <MfInput
                    label="设备名称"
                    placeholder="内网编译机"
                    maxLength={80}
                    required
                    value={sshName}
                    onChange={e => setSSHName(e.currentTarget.value)}
                  />
                  <MfInput
                    label="分组"
                    placeholder="选填"
                    maxLength={80}
                    value={sshGroup}
                    onChange={e => setSSHGroup(e.currentTarget.value)}
                  />
                </div>
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <MfInput
                    label="主机地址"
                    placeholder="192.168.1.50"
                    maxLength={255}
                    required
                    value={sshHost}
                    onChange={e => setSSHHost(e.currentTarget.value)}
                  />
                  <MfInput
                    type="number"
                    label="端口"
                    min={1}
                    max={65535}
                    value={sshPort}
                    onChange={e => setSSHPort(e.currentTarget.value)}
                    required
                  />
                </div>
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <MfInput
                    label="用户名"
                    required
                    value={sshUsername}
                    onChange={e => setSSHUsername(e.currentTarget.value)}
                  />
                  <MfSelect
                    label="认证方式"
                    value={sshAuthKind}
                    onChange={e => setSSHAuthKind(e.currentTarget.value as SSHAuthKind)}
                    options={[
                      { value: 'password', label: '密码' },
                      { value: 'private_key', label: 'SSH 私钥' },
                    ]}
                  />
                </div>
                {sshAuthKind === 'password' ? (
                  <MfPasswordInput
                    label="密码"
                    autoComplete="new-password"
                    required
                    value={sshSecret}
                    onChange={e => setSSHSecret(e.currentTarget.value)}
                  />
                ) : (
                  <MfTextarea
                    label="SSH 私钥"
                    rows={4}
                    required
                    value={sshSecret}
                    onChange={e => setSSHSecret(e.currentTarget.value)}
                  />
                )}
                <MfSelect
                  label="发起节点"
                  value={sshHostAgentID}
                  onChange={e => setSSHHostAgentID(e.currentTarget.value)}
                  options={[
                    { value: '', label: '服务端直连' },
                    ...hostAgents.map(agent => ({
                      value: agent.id,
                      label: `${agent.name}（${connections[agent.conn_state]} · ${platformLabels[agent.platform]}）`,
                    })),
                  ]}
                />
                {createSSH.isError && (
                  <MfAlert tone="danger" icon={<AlertCircle size={15} />}>
                    {errorText(createSSH.error)}
                  </MfAlert>
                )}
                <div className="flex justify-end pt-1">
                  <MfButton
                    type="submit"
                    variant="primary"
                    loading={createSSH.isPending}
                    disabled={!sshName.trim() || !sshHost.trim() || !sshUsername.trim() || !sshSecret}
                  >
                    添加 SSH 设备
                  </MfButton>
                </div>
              </div>
            </form>
          </div>
        )}

        {platform !== 'SSH' && details && (
          <div className="mf-card">
            <div className="flex flex-col gap-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>接入密钥</span>
                {!details.managed_by_env && (
                  <MfButton
                    size="xs"
                    variant="danger"
                    leftIcon={<RefreshCw size={13} />}
                    loading={rotate.isPending}
                    onClick={() => setRotateConfirmOpen(true)}
                  >
                    重置
                  </MfButton>
                )}
              </div>
              <div className="flex items-center gap-2">
                <div className="min-w-0 flex-1">
                  <MfInput
                    value={details.key}
                    readOnly
                    style={{ fontFamily: 'var(--mf-mono)' }}
                  />
                </div>
                <MfCopyButton value={details.key} />
              </div>
              {rotate.isError && <MfAlert tone="danger">{errorText(rotate.error)}</MfAlert>}
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12px]">
                <div className="flex items-center gap-1.5 min-w-0">
                  <span style={{ color: 'var(--mf-muted)' }}>地址</span>
                  <code
                    className="rounded-[6px] px-1.5 py-0.5 break-all"
                    style={{
                      background: 'var(--mf-card-subtle)',
                      color: 'var(--mf-ink)',
                      fontFamily: 'var(--mf-mono)',
                    }}
                  >
                    {details.server}
                  </code>
                </div>
                {details.fingerprint && (
                  <div className="flex items-center gap-1.5 min-w-0">
                    <span style={{ color: 'var(--mf-muted)' }}>指纹</span>
                    <code
                      className="rounded-[6px] px-1.5 py-0.5 break-all"
                      style={{
                        background: 'var(--mf-card-subtle)',
                        color: 'var(--mf-ink)',
                        fontFamily: 'var(--mf-mono)',
                      }}
                    >
                      {details.fingerprint}
                    </code>
                  </div>
                )}
              </div>
            </div>
          </div>
        )}
      </div>

      <MfModal
        opened={rotateConfirmOpen}
        onClose={() => setRotateConfirmOpen(false)}
        title="重置接入密钥"
        size="sm"
      >
        <div className="flex flex-col gap-4">
          <p className="m-0 text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
            旧密钥将无法用于新设备接入。
          </p>
          <div className="flex justify-end gap-2">
            <MfButton size="sm" onClick={() => setRotateConfirmOpen(false)}>取消</MfButton>
            <MfButton
              size="sm"
              variant="danger-solid"
              loading={rotate.isPending}
              onClick={() => {
                setRotateConfirmOpen(false)
                rotate.mutate()
              }}
            >
              确认重置
            </MfButton>
          </div>
        </div>
      </MfModal>
    </div>
  )
}
