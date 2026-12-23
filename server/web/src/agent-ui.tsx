import { useEffect, useId, useRef, useState } from 'react'
import { useIsMutating, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { LoaderCircle, RefreshCw } from 'lucide-react'
import { agentAPI, androidInstallerNames, browserExtensionKey, connectionKey, linuxInstallerNames, sshKey, windowsInstallerNames } from './agent-api'
import type { InstallerFile, OperationKind, Pairing, PendingHostKey, SSHAuthKind, WindowsInstallerFile, WindowsInstallerName } from './agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from './api'
import type { Device, Session } from './api'
import { connections, Panel } from './device-ui'

const formatDate = (time: number) => new Date(time).toLocaleString('zh-CN', { dateStyle: 'short', timeStyle: 'medium' })
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }

export function BrowserExtensionSection({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const key = browserExtensionKey(device.id)
  const online = device.conn_state === 'online' || device.conn_state === 'unstable'
  const [confirm, setConfirm] = useState(false)
  const status = useQuery({
    queryKey: key, queryFn: ({ signal }) => agentAPI.browserExtension(device.id, signal),
    enabled: online, gcTime: 0, retry: false, refetchOnMount: 'always',
  })
  const change = useMutation({
    mutationFn: (action: 'install' | 'uninstall') => agentAPI.changeBrowserExtension(device.id, action, session.csrf_token),
    onSuccess: data => client.setQueryData(key, data),
    onSettled: () => {
      setConfirm(false)
      return client.invalidateQueries({ queryKey: key })
    },
  })
  const data = status.data
  const installed = !!(data?.installed || data?.connected)
  const leftovers = !!(data?.registered || data?.bundle_present)
  const busy = !online || !data || status.isFetching || status.isError || change.isPending
  const locked = device.desktop_state !== 'unlocked'
  const summary = !online ? '设备离线'
    : status.isFetching ? '正在检测插件状态…'
    : status.isError || !data ? '插件状态不可用'
    : data.connected ? `已安装并连接（v${data.version}）`
    : installed ? '已安装（Chrome 未启动或扩展未连接）'
    : data.registered ? '存在注册表残留（未挂载扩展）'
    : data.bundle_present ? '存在扩展文件残留' : '未安装'
  const tone = online && !status.isFetching && !status.isError
    ? data?.connected ? 'online' : installed || leftovers ? 'unstable' : 'offline' : 'offline'

  return <section className="agent-section">
    <h3>Chrome 插件</h3>
    <div className="agent-actions">
      <span className={'connection ' + tone} role="status"><span aria-hidden="true" />{summary}</span>
      <button type="button" className="icon-button" disabled={!online || status.isFetching || change.isPending}
        onClick={() => void status.refetch()} title="刷新状态" aria-label="刷新 Chrome 插件状态"><RefreshCw size={16} /></button>
    </div>
    <div className="agent-actions">
      <button type="button" className="secondary-button" title={installed ? '插件已安装，无需重复安装' : undefined}
        disabled={busy || installed || locked || device.helper_state !== 'ready'} onClick={() => change.mutate('install')}>
        {change.isPending && change.variables === 'install'
          ? <><LoaderCircle size={15} className="spin" /> 正在自动安装…</> : installed ? '已安装' : '安装 Chrome 插件'}
      </button>
      <button type="button" className="danger-outline-button" disabled={busy || (!installed && !leftovers)}
        onClick={() => setConfirm(true)}>
        {change.isPending && change.variables === 'uninstall' ? '正在卸载…' : '卸载 Chrome 插件'}
      </button>
    </div>
    {confirm && <div className="agent-confirm">
      <p>确认卸载该设备上的 GhostHand Chrome 扩展并清理注册表？</p>
      <div className="agent-actions">
        <button type="button" className="danger-button" disabled={busy || (!installed && !leftovers)}
          onClick={() => change.mutate('uninstall')}>确认卸载</button>
        <button type="button" className="text-button" disabled={change.isPending} onClick={() => setConfirm(false)}>取消</button>
      </div>
    </div>}
    {online && !installed && locked && <p>请先在下方使用远程解锁，或在设备上解锁桌面后再安装。</p>}
    {online && !installed && !locked && device.helper_state !== 'ready' && <p>Windows 执行器就绪后即可安装。</p>}
    {online && status.isError && <p role="alert">{errorText(status.error)}</p>}
    {data?.error && online && !status.isFetching && !status.isError && <p>{data.error}</p>}
    {change.isError && <p role="alert">{errorText(change.error)}</p>}
    {change.isSuccess && <p role="status">{change.data.message}</p>}
  </section>
}

const pairingPlatforms = ['Windows', 'Linux', 'Android', 'SSH'] as const
const windowsInstallerFilesKey = ['pairing', 'windows-files'] as const
const linuxInstallerFilesKey = ['pairing', 'linux-files'] as const
const androidInstallerFilesKey = ['pairing', 'android-files'] as const

function WindowsInstallerFileRow({ name, saved, statusLoaded, csrf }: {
  name: WindowsInstallerName
  saved: WindowsInstallerFile | undefined
  statusLoaded: boolean
  csrf: string
}) {
  const client = useQueryClient()
  const input = useRef<HTMLInputElement>(null)
  const [progress, setProgress] = useState(0)
  const mutationKey = ['pairing', 'windows-upload', name] as const
  const upload = useMutation({
    mutationKey,
    mutationFn: (file: File) => agentAPI.uploadWindowsInstallerFile(name, file, csrf, setProgress),
    onSuccess: async savedFile => {
      await client.cancelQueries({ queryKey: windowsInstallerFilesKey, exact: true })
      client.setQueryData<WindowsInstallerFile[]>(windowsInstallerFilesKey, files =>
        files && [...files.filter(file => file.name !== name), savedFile])
      void client.invalidateQueries({ queryKey: windowsInstallerFilesKey, exact: true })
    },
  })
  const uploading = useIsMutating({ mutationKey, exact: true }) > 0
  const percent = upload.isPending ? progress : undefined
  const action = saved ? '替换' : '上传'

  return <li>
    {uploading && <div className="pairing-file-fill" aria-hidden="true" style={{ width: `${percent ?? 0}%` }} />}
    <div className="pairing-file-label">
      <strong>{name}</strong>
      <span aria-live="polite">{saved ? `已上传 · ${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : statusLoaded ? '未上传' : '—'}</span>
    </div>
    <input type="file" ref={input} accept=".exe" hidden onChange={event => {
      const file = event.currentTarget.files?.[0]
      event.currentTarget.value = ''
      if (!file || uploading) return
      setProgress(0)
      upload.mutate(file)
    }} />
    {uploading ? <span className="pairing-file-progress" role="progressbar" aria-label={`${name} 上传进度`}
      aria-valuenow={percent} aria-valuetext={percent === 100 ? '100%，正在保存' : undefined}>
      {percent === undefined ? '上传中…' : percent === 100 ? '100% · 保存中' : `${percent}%`}
    </span> : <button type="button" className="secondary-button" aria-label={`${action} ${name}`}
      onClick={() => input.current?.click()}>{action}</button>}
    {upload.isError && <p role="alert">{errorText(upload.error)}</p>}
  </li>
}

function InstallerFileRow<Name extends string>({ name, saved, statusLoaded, filesKey, uploadFile, downloadURL }: {
  name: Name
  saved: InstallerFile<Name> | undefined
  statusLoaded: boolean
  filesKey: readonly string[]
  uploadFile: (file: File, progress: (percent: number) => void) => Promise<InstallerFile<Name>>
  downloadURL?: string
}) {
  const client = useQueryClient()
  const input = useRef<HTMLInputElement>(null)
  const [progress, setProgress] = useState(0)
  const mutationKey = [...filesKey, 'upload', name] as const
  const upload = useMutation({
    mutationKey,
    mutationFn: (file: File) => uploadFile(file, setProgress),
    onSuccess: async savedFile => {
      await client.cancelQueries({ queryKey: filesKey, exact: true })
      client.setQueryData<InstallerFile<Name>[]>(filesKey, files =>
        files && [...files.filter(file => file.name !== name), savedFile])
      void client.invalidateQueries({ queryKey: filesKey, exact: true })
    },
  })
  const uploading = useIsMutating({ mutationKey, exact: true }) > 0
  const percent = upload.isPending ? progress : undefined
  const action = saved ? '替换' : '上传'

  return <li>
    {uploading && <div className="pairing-file-fill" aria-hidden="true" style={{ width: `${percent ?? 0}%` }} />}
    <div className="pairing-file-label">
      <strong>{name}</strong>
      <span aria-live="polite">{saved ? `已上传 · ${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : statusLoaded ? '未上传' : '—'}</span>
    </div>
    <input type="file" ref={input} hidden onChange={event => {
      const file = event.currentTarget.files?.[0]
      event.currentTarget.value = ''
      if (!file || uploading) return
      setProgress(0)
      upload.mutate(file)
    }} />
    {uploading ? <span className="pairing-file-progress" role="progressbar" aria-label={`${name} 上传进度`}
      aria-valuenow={percent} aria-valuetext={percent === 100 ? '100%，正在保存' : undefined}>
      {percent === undefined ? '上传中…' : percent === 100 ? '100% · 保存中' : `${percent}%`}
    </span> : <button type="button" className="secondary-button" aria-label={`${action} ${name}`}
      onClick={() => input.current?.click()}>{action}</button>}
    {saved && downloadURL && <a className="text-button" href={downloadURL} download>下载</a>}
    {upload.isError && <p role="alert">{errorText(upload.error)}</p>}
  </li>
}

function PairingKeySection({ panelId, details, copiedKey, onCopyKey, confirmRotate, setConfirmRotate, rotate }: {
  panelId: string
  details: Pairing | undefined
  copiedKey: boolean
  onCopyKey: (text: string) => void
  confirmRotate: boolean
  setConfirmRotate: (value: boolean) => void
  rotate: { isPending: boolean; isError: boolean; error: unknown; mutate: () => void }
}) {
  return <section className="agent-section">
    {details && <>
      <div className="agent-kv">
        <label htmlFor={panelId} className="pairing-key-label">服务端固定接入密钥</label>
        <div className="settings-model-row">
          <input id={panelId} value={details.key} readOnly spellCheck={false} onFocus={event => event.currentTarget.select()} />
          <button type="button" className="secondary-button" onClick={() => onCopyKey(details.key)}>
            {copiedKey ? '已复制' : '复制密钥'}
          </button>
        </div>
      </div>
      <img className="pairing-qr" alt="设备接入二维码" src={'data:image/png;base64,' + details.qr_png} />
      <dl className="agent-kv">
        <dt>控制端地址</dt><dd><code>{details.server}</code></dd>
        {details.fingerprint && <><dt>证书指纹</dt><dd><code>{details.fingerprint}</code></dd></>}
      </dl>
      {!details.managed_by_env && (
        confirmRotate ? (
          <div className="agent-confirm">
            <p>重置固定密钥后，旧密钥将无法用于新设备接入或手动重连（已在线连接会保持至下次重启）。确定重置？</p>
            <div className="agent-actions">
              <button type="button" className="secondary-button" disabled={rotate.isPending} onClick={() => rotate.mutate()}>
                {rotate.isPending ? '正在重置…' : '确认重置'}
              </button>
              <button type="button" className="text-button" disabled={rotate.isPending} onClick={() => setConfirmRotate(false)}>取消</button>
            </div>
          </div>
        ) : (
          <button type="button" className="secondary-button" onClick={() => setConfirmRotate(true)}>重置固定密钥</button>
        )
      )}
      {details.managed_by_env && <p>当前固定密钥由环境变量 GH_NODE_KEY 管理。</p>}
      {rotate.isError && <p role="alert">{errorText(rotate.error)}</p>}
    </>}
  </section>
}

export function PairingPanel({ session, devices, onSelectDevice, close }: {
  session: Session
  devices: Device[]
  onSelectDevice?: (id: string) => void
  close: () => void
}) {
  const client = useQueryClient()
  const panelId = useId()
  const [platform, setPlatform] = useState<typeof pairingPlatforms[number]>('Windows')
  const keyQuery = ['pairing'] as const
  const pairing = useQuery({ queryKey: keyQuery, queryFn: ({ signal }) => agentAPI.getPairing(signal), gcTime: 0 })
  const files = useQuery({ queryKey: windowsInstallerFilesKey, queryFn: ({ signal }) => agentAPI.windowsInstallerFiles(signal) })
  const linuxFiles = useQuery({ queryKey: linuxInstallerFilesKey, queryFn: ({ signal }) => agentAPI.linuxInstallerFiles(signal) })
  const androidFiles = useQuery({
    queryKey: androidInstallerFilesKey,
    queryFn: ({ signal }) => agentAPI.androidInstallerFiles(signal),
    enabled: platform === 'Android',
  })
  const [confirmRotate, setConfirmRotate] = useState(false)
  const [copied, setCopied] = useState<'key' | 'svc' | 'linux' | null>(null)
  const rotate = useMutation({
    mutationFn: () => agentAPI.rotatePairingKey(session.csrf_token),
    onSuccess: data => {
      setConfirmRotate(false)
      client.setQueryData(keyQuery, data)
    },
  })

  // SSH pairing form state
  const [sshName, setSSHName] = useState('')
  const [sshGroup, setSSHGroup] = useState('')
  const [sshHost, setSSHHost] = useState('')
  const [sshPort, setSSHPort] = useState(22)
  const [sshUsername, setSSHUsername] = useState('root')
  const [sshAuthKind, setSSHAuthKind] = useState<SSHAuthKind>('password')
  const [sshSecret, setSSHSecret] = useState('')
  const [sshHostAgentID, setSSHHostAgentID] = useState('')

  const hostAgents = devices.filter(d => !d.is_demo && !d.revoked && !d.ssh_managed && d.id !== FREE_CHAT_ID)

  const createSSH = useMutation({
    mutationFn: () => agentAPI.createSSH({
      name: sshName.trim(),
      group: sshGroup.trim(),
      host: sshHost.trim(),
      port: Number.isFinite(sshPort) && sshPort > 0 ? sshPort : 22,
      username: sshUsername.trim(),
      auth_kind: sshAuthKind,
      secret: sshSecret,
      host_agent_id: sshHostAgentID,
    }, session.csrf_token),
    onSuccess: async result => {
      await client.invalidateQueries({ queryKey: devicesKey })
      if (onSelectDevice) onSelectDevice(result.device_id)
      else close()
    },
  })

  const details = pairing.data
  const svcCmd = details?.windows_install_command
  const linuxCmd = details?.linux_install_command
  const installerReady = files.isSuccess && windowsInstallerNames.every(name => files.data.some(file => file.name === name))
  const linuxInstallerReady = linuxFiles.isSuccess && linuxInstallerNames.every(name => linuxFiles.data.some(file => file.name === name))

  async function copyText(kind: 'key' | 'svc' | 'linux', text: string) {
    try {
      await navigator.clipboard.writeText(text)
      setCopied(kind)
      window.setTimeout(() => setCopied(current => current === kind ? null : current), 1600)
    } catch {
      // Ignore clipboard permission errors.
    }
  }

  return (
    <Panel title="接入设备" className="settings-panel" close={close}>
      <div className="settings-nav" role="tablist" aria-label="设备平台">
        {pairingPlatforms.map((name, index) => <button key={name} type="button" role="tab"
          className="settings-section-button" id={panelId + '-tab-' + name} aria-controls={panelId + '-' + name}
          aria-selected={platform === name} tabIndex={platform === name ? 0 : -1} onClick={() => setPlatform(name)}
          onKeyDown={event => {
            const last = pairingPlatforms.length - 1
            const next = event.key === 'ArrowRight' ? (index + 1) % pairingPlatforms.length
              : event.key === 'ArrowLeft' ? (index + last) % pairingPlatforms.length
              : event.key === 'Home' ? 0 : event.key === 'End' ? last : -1
            if (next < 0) return
            event.preventDefault()
            setPlatform(pairingPlatforms[next])
            document.getElementById(panelId + '-tab-' + pairingPlatforms[next])?.focus()
          }}>{name}</button>)}
      </div>

      <div role="tabpanel" id={panelId + '-Windows'} aria-labelledby={panelId + '-tab-Windows'} hidden={platform !== 'Windows'}>
        <section className="agent-section pairing-install">
          <h3>Windows 安装文件</h3>
          <p>分别上传三个 Windows x64 EXE。Helper 请使用自包含版本。</p>
          {files.isPending && <p role="status">正在读取上传状态…</p>}
          {files.isError && <p role="alert">{errorText(files.error)} <button type="button" className="text-button" onClick={() => void files.refetch()}>重试</button></p>}
          <ul className="pairing-files">
            {windowsInstallerNames.map(name => <WindowsInstallerFileRow key={name} name={name}
              saved={files.data?.find(file => file.name === name)} statusLoaded={files.isSuccess} csrf={session.csrf_token} />)}
          </ul>
          {pairing.isPending && <p role="status">正在读取服务端接入密钥…</p>}
          {pairing.isError && <p role="alert">{errorText(pairing.error)} <button type="button" className="text-button" onClick={() => void pairing.refetch()}>重试</button></p>}
          <div className="agent-actions">
            <h3>安装为 Windows 服务</h3>
            {installerReady && svcCmd && <button type="button" className="text-button" onClick={() => void copyText('svc', svcCmd)}>
              {copied === 'svc' ? '已复制' : '复制命令'}
            </button>}
          </div>
          {installerReady && svcCmd ? <>
            <p>在新设备上以管理员身份打开 64 位 PowerShell，粘贴并运行这一条命令。</p>
            <pre className="agent-code">{svcCmd}</pre>
          </> : details && !svcCmd ? <p>请将控制端地址配置为 HTTPS，以生成 Windows 安装命令。</p>
            : files.isSuccess && <p>上传全部三个文件后即可复制安装命令。</p>}
        </section>
        <PairingKeySection
          panelId={panelId + '-win-key'}
          details={details}
          copiedKey={copied === 'key'}
          onCopyKey={text => void copyText('key', text)}
          confirmRotate={confirmRotate}
          setConfirmRotate={setConfirmRotate}
          rotate={rotate}
        />
      </div>

      <div role="tabpanel" id={panelId + '-Linux'} aria-labelledby={panelId + '-tab-Linux'} hidden={platform !== 'Linux'}>
        <section className="agent-section pairing-install">
          <h3>Linux 安装文件</h3>
          <p>上传静态编译好的 Linux 64 位二进制文件 ghosthand-core（CGO_ENABLED=0，同时兼容 Debian 与 Alpine）。</p>
          {linuxFiles.isPending && <p role="status">正在读取上传状态…</p>}
          {linuxFiles.isError && <p role="alert">{errorText(linuxFiles.error)} <button type="button" className="text-button" onClick={() => void linuxFiles.refetch()}>重试</button></p>}
          <ul className="pairing-files">
            {linuxInstallerNames.map(name => <InstallerFileRow key={name} name={name} filesKey={linuxInstallerFilesKey}
              saved={linuxFiles.data?.find(file => file.name === name)} statusLoaded={linuxFiles.isSuccess}
              uploadFile={(file, progress) => agentAPI.uploadLinuxInstallerFile(name, file, session.csrf_token, progress)} />)}
          </ul>
          {pairing.isPending && <p role="status">正在读取服务端接入密钥…</p>}
          {pairing.isError && <p role="alert">{errorText(pairing.error)} <button type="button" className="text-button" onClick={() => void pairing.refetch()}>重试</button></p>}
          <div className="agent-actions">
            <h3>安装为 Linux 服务</h3>
            {linuxInstallerReady && linuxCmd && <button type="button" className="text-button" onClick={() => void copyText('linux', linuxCmd)}>
              {copied === 'linux' ? '已复制' : '复制命令'}
            </button>}
          </div>
          {linuxInstallerReady && linuxCmd ? <>
            <p>在新设备上以 root 身份打开 Linux 终端，粘贴并运行这一条命令（自动识别 Debian systemd 与 Alpine OpenRC）。</p>
            <pre className="agent-code">{linuxCmd}</pre>
          </> : details && !linuxCmd ? <p>请将控制端地址配置为 HTTPS，以生成 Linux 安装命令。</p>
            : linuxFiles.isSuccess && <p>上传 ghosthand-core 后即可复制安装命令。</p>}
        </section>
        <PairingKeySection
          panelId={panelId + '-linux-key'}
          details={details}
          copiedKey={copied === 'key'}
          onCopyKey={text => void copyText('key', text)}
          confirmRotate={confirmRotate}
          setConfirmRotate={setConfirmRotate}
          rotate={rotate}
        />
      </div>

      <div role="tabpanel" id={panelId + '-Android'} aria-labelledby={panelId + '-tab-Android'} hidden={platform !== 'Android'}>
        <section className="agent-section pairing-install">
          <h3>Android 安装包</h3>
          <p>适用于已 Root 的 Android 9–15 ARM64 手机。Core 单独上传后可用于远程升级。</p>
          {androidFiles.isPending && <p role="status">正在读取上传状态…</p>}
          {androidFiles.isError && <p role="alert">{errorText(androidFiles.error)} <button type="button" className="text-button" onClick={() => void androidFiles.refetch()}>重试</button></p>}
          <ul className="pairing-files">
            {androidInstallerNames.map(name => <InstallerFileRow key={name} name={name} filesKey={androidInstallerFilesKey}
              saved={androidFiles.data?.find(file => file.name === name)} statusLoaded={androidFiles.isSuccess}
              uploadFile={(file, progress) => agentAPI.uploadAndroidInstallerFile(name, file, session.csrf_token, progress)}
              downloadURL={agentAPI.androidInstallerURL(name)} />)}
          </ul>
        </section>
        <section className="agent-section">
          <h3>通过 APK 接入</h3>
          <p>安装 GhostHand.apk 并授权 Root，点击「安装核心模块」。扫描下方二维码，核对地址并保存配对，Core 会立即连接。</p>
          <h3>通过 Root 管理器接入</h3>
          <p>在 Magisk、KernelSU 或 APatch 导入 ghosthand-module.zip 并重启。打开已安装的 GhostHand，扫描下方二维码并保存配对。</p>
          <p>需要操作手机界面时，在 Android 设置中启用 GhostHand 执行器的无障碍服务。</p>
          {pairing.isPending && <p role="status">正在读取服务端接入密钥…</p>}
          {pairing.isError && <p role="alert">{errorText(pairing.error)} <button type="button" className="text-button" onClick={() => void pairing.refetch()}>重试</button></p>}
        </section>
        <PairingKeySection panelId={panelId + '-android-key'} details={details} copiedKey={copied === 'key'}
          onCopyKey={text => void copyText('key', text)} confirmRotate={confirmRotate}
          setConfirmRotate={setConfirmRotate} rotate={rotate} />
      </div>

      <div role="tabpanel" id={panelId + '-SSH'} aria-labelledby={panelId + '-tab-SSH'} hidden={platform !== 'SSH'}>
        <section className="agent-section">
          <h3>SSH 零客户端接入 Linux</h3>
          <p>无需在目标 Linux 上安装客户端。添加设备后，在聊天页点击「连接」，由所选宿主 Agent 或服务端发起 SSH 登录。</p>
          <form className="rdp-form" onSubmit={event => {
            event.preventDefault()
            if (!createSSH.isPending) createSSH.mutate()
          }}>
            <div className="ssh-form-row equal">
              <label>
                设备名称
                <input value={sshName} onChange={e => setSSHName(e.target.value)} placeholder="例如：内网编译机" maxLength={80} required />
              </label>
              <label>
                设备分组（选填）
                <input value={sshGroup} onChange={e => setSSHGroup(e.target.value)} placeholder="例如：生产集群" maxLength={80} />
              </label>
            </div>
            <div className="ssh-form-row">
              <label>
                主机地址
                <input value={sshHost} onChange={e => setSSHHost(e.target.value)} placeholder="IP 或域名，如 192.168.1.50" maxLength={255} required />
              </label>
              <label>
                SSH 端口
                <input type="number" min={1} max={65535} value={Number.isNaN(sshPort) ? '' : sshPort}
                  onChange={e => setSSHPort(e.target.valueAsNumber)} required />
              </label>
            </div>
            <div className="ssh-form-row equal">
              <label>
                登录用户名
                <input value={sshUsername} onChange={e => setSSHUsername(e.target.value)} placeholder="root / ubuntu" maxLength={128} required />
              </label>
              <label>
                认证方式
                <select value={sshAuthKind} onChange={e => setSSHAuthKind(e.target.value as SSHAuthKind)}>
                  <option value="password">密码认证</option>
                  <option value="private_key">SSH 私钥</option>
                </select>
              </label>
            </div>
            {sshAuthKind === 'password' ? (
              <label>
                登录密码
                <input type="password" value={sshSecret} onChange={e => setSSHSecret(e.target.value)} placeholder="输入 SSH 登录密码" autoComplete="new-password" required />
              </label>
            ) : (
              <label>
                SSH 私钥（PEM / OpenSSH 格式）
                <textarea rows={4} value={sshSecret} onChange={e => setSSHSecret(e.target.value)}
                  placeholder="-----BEGIN OPENSSH PRIVATE KEY-----" required />
              </label>
            )}
            <label>
              SSH 登录发起节点（宿主 Agent）
              <select value={sshHostAgentID} onChange={e => setSSHHostAgentID(e.target.value)}>
                <option value="">服务端直接登录（由 GhostHand 服务端直接发起 SSH 连接并登录）</option>
                {hostAgents.map(agent => (
                  <option key={agent.id} value={agent.id}>
                    由「{agent.name}」（{connections[agent.conn_state]} · {platformLabels[agent.platform]}）的 Agent 完成 SSH 登录
                  </option>
                ))}
              </select>
            </label>
            {createSSH.isError && <p role="alert">{errorText(createSSH.error)}</p>}
            <div className="agent-actions">
              <button type="submit" className="primary-button" disabled={createSSH.isPending || !sshName.trim() || !sshHost.trim() || !sshUsername.trim() || !sshSecret}>
                {createSSH.isPending ? <><LoaderCircle size={15} className="spin" /> 正在添加…</> : '添加 SSH 设备'}
              </button>
            </div>
          </form>
        </section>
      </div>
    </Panel>
  )
}

export function useSSHConnection(device: Device, session: Session) {
  const client = useQueryClient()
  const key = sshKey(device.id)
  const status = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => agentAPI.sshStatus(device.id, signal),
    enabled: !!device.ssh_managed,
    refetchOnMount: 'always',
  })
  const action = useMutation({
    mutationFn: async (operation: 'connect' | 'disconnect' | PendingHostKey) => {
      if (operation === 'disconnect') {
        await agentAPI.disconnectSSH(device.id, session.csrf_token)
        return null
      }
      if (operation !== 'connect') await agentAPI.confirmSSHKey(device.id, operation, session.csrf_token)
      return agentAPI.reconnectSSH(device.id, session.csrf_token)
    },
    onSettled: () => Promise.all([
      client.invalidateQueries({ queryKey: devicesKey }),
      client.invalidateQueries({ queryKey: key }),
    ]),
  })
  return { status, action }
}

const sshErrors: Record<string, string> = {
  E_SSH_HOST_KEY_UNCONFIRMED: 'SSH 主机指纹尚未确认，请重新连接以获取指纹。',
  E_SSH_HOST_KEY_MISMATCH: 'SSH 主机指纹已变化，连接已阻止。请向管理员核实。',
  E_SSH_AUTH_FAILED: 'SSH 认证失败，请检查用户名和凭据。',
  E_SSH_PRIVATE_KEY_INVALID: 'SSH 私钥格式无效。',
  E_SSH_KEEPALIVE_TIMEOUT: 'SSH 连接超时，请检查网络和端口。',
  E_SSH_DISCONNECTED: 'SSH 连接已中断，请检查目标是否可达。',
}

export function SSHFeedback({ connection, busy }: { connection: ReturnType<typeof useSSHConnection>; busy: boolean }) {
  const { status, action } = connection
  const data = status.data
  const pending = data?.pending_host_key
  const phase = data?.phase
  const waiting = phase === 'connecting' || phase === 'authenticating' || phase === 'reconnecting'
  const error = action.error || status.error
  const reason = data?.last_error
  if (action.isPending) return null
  return <>
    {error && <p className="inline-error ssh-connection-error" role="alert">{errorText(error)}</p>}
    {pending && data && !status.isError ? (
      <div className="ssh-connection-error" role="status" key={pending.generation}>
        <p>首次连接 <code>{data.username}@{data.host}:{data.port}</code>，请通过服务器控制台或管理员核对主机指纹。</p>
        <code>{pending.host_key_fp}</code>
        <div className="agent-actions">
          <button type="button" className="secondary-button" disabled={busy || status.isFetching}
            onClick={() => action.mutate(pending)}>指纹一致，确认并连接</button>
          <button type="button" className="text-button" disabled={busy}
            onClick={() => action.mutate('disconnect')}>取消</button>
        </div>
      </div>
    ) : !error && waiting ? (
      <p className="settings-hint ssh-connection-error" role="status">正在等待宿主节点完成 SSH 连接…</p>
    ) : !error && reason ? (
      <p className="inline-error ssh-connection-error" role="alert">{sshErrors[reason] ?? reason}</p>
    ) : !error && !data?.enabled && !phase && action.data?.phase === 'awaiting_host_key' ? (
      <p className="settings-hint ssh-connection-error" role="status">{action.data.message}</p>
    ) : null}
  </>
}

export function SSHSection({ device, devices, session }: { device: Device; devices: Device[]; session: Session }) {
  const client = useQueryClient()
  const key = sshKey(device.id)
  const connection = useSSHConnection(device, session)
  const { status, action } = connection
  const hostAgents = devices.filter(d => !d.is_demo && !d.revoked && !d.ssh_managed && d.id !== FREE_CHAT_ID && d.id !== device.id)
  const [host, setHost] = useState('')
  const [port, setPort] = useState(22)
  const [username, setUsername] = useState('')
  const [authKind, setAuthKind] = useState<SSHAuthKind>('password')
  const [secret, setSecret] = useState('')
  const [hostAgentID, setHostAgentID] = useState('')
  const [editingInit, setEditingInit] = useState(false)

  const data = status.data
  useEffect(() => {
    if (!data || editingInit) return
    setEditingInit(true)
    setHost(data.host)
    setPort(data.port)
    setUsername(data.username)
    setAuthKind(data.auth_kind)
    setHostAgentID(data.host_agent_id)
  }, [data, editingInit])

  const save = useMutation({
    mutationFn: () => agentAPI.updateSSH(device.id, {
      host: host.trim(),
      port: Number.isFinite(port) && port > 0 ? port : 22,
      username: username.trim(),
      auth_kind: authKind,
      secret,
      host_agent_id: hostAgentID,
    }, session.csrf_token),
    onSuccess: () => {
      setSecret('')
      action.reset()
      void client.invalidateQueries({ queryKey: key })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
  })
  const busy = action.isPending || save.isPending || !!device.revoked

  return <section className="agent-section">
    <h3>SSH 连接管理</h3>
    {status.isPending && <p role="status">正在加载 SSH 配置…</p>}
    <SSHFeedback connection={connection} busy={busy} />
    {data && <>
      <dl className="agent-kv">
        <dt>目标地址</dt><dd><code>{data.username}@{data.host}:{data.port}</code></dd>
        <dt>登录发起节点</dt><dd>{data.host_agent_id ? (data.host_agent_name || data.host_agent_id) + '（宿主 Agent）' : '服务端直接登录'}</dd>
        {data.host_key_fp && <><dt>主机指纹</dt><dd><code>{data.host_key_fp}</code></dd></>}
      </dl>
      <div className="agent-actions">
        <button type="button" className="secondary-button" disabled={busy} onClick={() => action.mutate('connect')}>
          {action.isPending && action.variables !== 'disconnect' ? '正在连接…' : (device.conn_state === 'online' || device.conn_state === 'unstable' ? '重新连接' : '连接')}
        </button>
        <button type="button" className="text-button" disabled={busy || !data.enabled} onClick={() => action.mutate('disconnect')}>
          {action.isPending && action.variables === 'disconnect' ? '正在断开…' : '断开连接'}
        </button>
      </div>
      <details className="rdp-disclosure">
        <summary>编辑 SSH 配置与凭据</summary>
        <form className="rdp-form" onSubmit={event => {
          event.preventDefault()
          if (!busy) save.mutate()
        }}>
          <div className="ssh-form-row">
            <label>
              主机地址
              <input value={host} onChange={e => setHost(e.target.value)} required />
            </label>
            <label>
              端口
              <input type="number" min={1} max={65535} value={Number.isNaN(port) ? '' : port}
                onChange={e => setPort(e.target.valueAsNumber)} required />
            </label>
          </div>
          <div className="ssh-form-row equal">
            <label>
              用户名
              <input value={username} onChange={e => setUsername(e.target.value)} required />
            </label>
            <label>
              认证方式
              <select value={authKind} onChange={e => setAuthKind(e.target.value as SSHAuthKind)}>
                <option value="password">密码认证</option>
                <option value="private_key">SSH 私钥</option>
              </select>
            </label>
          </div>
          {authKind === 'password' ? (
            <label>
              新密码（留空则保持原密码不变）
              <input type="password" value={secret} onChange={e => setSecret(e.target.value)} autoComplete="new-password" placeholder="留空保持不变" />
            </label>
          ) : (
            <label>
              新 SSH 私钥（留空则保持原私钥不变）
              <textarea rows={3} value={secret} onChange={e => setSecret(e.target.value)} placeholder="留空保持不变" />
            </label>
          )}
          <label>
            SSH 登录发起节点（宿主 Agent）
            <select value={hostAgentID} onChange={e => setHostAgentID(e.target.value)}>
              <option value="">服务端直接登录</option>
              {hostAgents.map(agent => (
                <option key={agent.id} value={agent.id}>
                  由「{agent.name}」（{connections[agent.conn_state]} · {platformLabels[agent.platform]}）的 Agent 登录
                </option>
              ))}
            </select>
          </label>
          {save.isError && <p role="alert">{errorText(save.error)}</p>}
          {save.isSuccess && <p role="status">SSH 配置已保存，可按需连接。</p>}
          <div className="agent-actions">
            <button type="submit" className="secondary-button" disabled={busy || !host.trim() || !username.trim()}>
              {save.isPending ? '保存中…' : '保存配置'}
            </button>
          </div>
        </form>
      </details>
    </>}
  </section>
}

const operationNames: Record<OperationKind, string> = {
  'log.collect': '拉取日志', 'agent.restart': '重启 Core', 'helper.restart': '重启执行器',
  'agent.update': '升级节点', 'agent.rollback': '回滚', 'agent.uninstall': '卸载 GhostHand',
  'android.apk_update': '升级执行器 APK', 'device.reboot': '重启手机', 'device.wake': '唤醒屏幕', 'device.screen_off': '熄屏',
}
const operationStates = {
  queued: '待处理', accepted: '已接收', running: '执行中', succeeded: '已完成',
  failed: '失败', cancelled: '已取消', expired: '已过期', unknown: '待核实',
}

function operationPending(state: keyof typeof operationStates) {
  return state === 'queued' || state === 'accepted' || state === 'running'
}

export function DeviceOperations({ device, session }: { device: Device; session: Session }) {
  const client = useQueryClient()
  const key = connectionKey(device.id)
  const [hours, setHours] = useState(4)
  const [confirm, setConfirm] = useState<'revoke' | 'agent.rollback' | 'agent.uninstall' | 'device.reboot' | 'clear' | null>(null)
  const history = useQuery({
    queryKey: key, queryFn: ({ signal }) => agentAPI.history(device.id, signal),
    refetchInterval: query => query.state.data?.operations.some(operation => operationPending(operation.state)) ? 5000 : false,
  })
  const action = useMutation({
    mutationFn: async (kind: OperationKind | 'revoke' | 'restore' | 'clear') => {
      if (kind === 'revoke') {
        await agentAPI.revoke(device.id, session.csrf_token)
      } else if (kind === 'restore') {
        await agentAPI.restore(device.id, session.csrf_token)
      } else if (kind === 'clear') {
        await agentAPI.clearOperations(device.id, session.csrf_token)
      } else {
        await agentAPI.operate(device.id, kind, kind === 'log.collect' ? hours : undefined, session.csrf_token)
      }
    },
    onSuccess: () => {
      setConfirm(null)
      void client.invalidateQueries({ queryKey: key })
    },
  })
  const data = history.data
  const outstanding = (kind: OperationKind) => data?.operations.some(op => op.kind === kind && operationPending(op.state))
  const uninstallPending = outstanding('agent.uninstall')
  const updatePending = outstanding('agent.update')
  const hasClearableOperations = Boolean(data?.operations.some(op => !operationPending(op.state)))
  const busy = action.isPending || !data || data.revoked || uninstallPending
  const android = device.platform === 'android'
  const supportsMaintenancePlatform = device.platform === 'windows' || device.platform === 'linux' || android
  const online = device.conn_state === 'online'
  const maintenancePending = updatePending || outstanding('android.apk_update') || outstanding('device.reboot')

  return (
    <>
      <section className="agent-section">
        <h3>远程运维</h3>
        {data?.version && <p>Core {data.version}</p>}
        {data?.revoked && (
          <div className="agent-actions">
            <p>设备凭证已吊销。</p>
            <button type="button" className="secondary-button" disabled={action.isPending} onClick={() => action.mutate('restore')}>恢复接入</button>
          </div>
        )}
        {history.isPending && <p role="status">正在加载运维记录…</p>}
        {history.isError && <p role="alert">{errorText(history.error)} <button className="text-button" onClick={() => void history.refetch()}>重试</button></p>}
        <form className="agent-actions" onSubmit={event => { event.preventDefault(); action.mutate('log.collect') }}>
          <label>最近 <input type="number" value={Number.isNaN(hours) ? '' : hours} onChange={event => setHours(event.target.valueAsNumber)}
            min={1} max={168} required aria-label="日志小时数" /> 小时</label>
          <button className="secondary-button" disabled={busy || outstanding('log.collect')}>拉取日志</button>
          {supportsMaintenancePlatform && <button type="button" className="secondary-button"
            disabled={busy || !data?.can_update || device.conn_state !== 'online' || maintenancePending || outstanding('agent.restart') || outstanding('agent.rollback')}
            title="使用「接入设备」中已上传的 Core，升级期间设备会短暂断开"
            onClick={() => action.mutate('agent.update')}>
            {updatePending || (action.isPending && action.variables === 'agent.update') ? '升级中…' : android ? '升级 Core' : '升级节点'}
          </button>}
        </form>
        <div className="agent-actions">
          <button type="button" className="secondary-button" disabled={busy || maintenancePending || outstanding('agent.restart')} onClick={() => action.mutate('agent.restart')}>重启 Core</button>
          {(device.platform === 'windows' || android) && <button type="button" className="secondary-button"
            disabled={busy || maintenancePending || outstanding('helper.restart')} onClick={() => action.mutate('helper.restart')}>
            {android ? '重启执行器 APK' : '重启执行器'}
          </button>}
          {android && <>
            <button type="button" className="secondary-button" disabled={busy || !online || !data?.can_update || maintenancePending}
              onClick={() => action.mutate('android.apk_update')}>升级执行器 APK</button>
            <button type="button" className="secondary-button" disabled={busy || !online || outstanding('device.wake')}
              onClick={() => action.mutate('device.wake')}>唤醒屏幕</button>
            <button type="button" className="secondary-button" disabled={busy || !online || outstanding('device.screen_off')}
              onClick={() => action.mutate('device.screen_off')}>熄屏</button>
            <button type="button" className="secondary-button" disabled={busy || !online || maintenancePending}
              onClick={() => setConfirm('device.reboot')}>重启手机</button>
          </>}
          {device.platform === 'windows' && <>
            <button type="button" className="secondary-button" disabled={busy || updatePending || outstanding('agent.rollback')} onClick={() => setConfirm('agent.rollback')}>回滚版本</button>
          </>}
          <button type="button" className="text-button" disabled={busy} onClick={() => setConfirm('revoke')}>吊销凭证</button>
          {supportsMaintenancePlatform && <button type="button" className="secondary-button"
            disabled={busy || !data?.can_uninstall || data.operations.some(op => operationPending(op.state))}
            onClick={() => setConfirm('agent.uninstall')}>卸载节点</button>}
          <button type="button" className="secondary-button"
            disabled={action.isPending || !hasClearableOperations}
            title={hasClearableOperations ? '清除已结束的远程运维记录' : '暂无可清除的历史运维记录'}
            onClick={() => setConfirm('clear')}>
            {action.isPending && action.variables === 'clear' ? '清除中…' : '清除记录'}
          </button>
        </div>
        {supportsMaintenancePlatform && data && !data.revoked && !data.can_update &&
          <p>此设备需先安装支持远程升级的 Core 服务。</p>}
        {supportsMaintenancePlatform && data && !data.revoked && !data.can_uninstall &&
          <p>此设备尚未上报远程卸载能力。</p>}
        {confirm && (
          <div className="agent-confirm">
            {confirm === 'agent.uninstall'
              ? <p>卸载「{device.name}」上的 GhostHand？节点收到指令后会删除服务、程序及本地配置和日志。重新接入需要安装并配对。</p>
              : confirm === 'device.reboot' ? <p>确认重启「{device.name}」？连接与当前任务将中断。</p>
              : confirm === 'clear' ? <p>确认清除该设备已结束的远程运维记录及对应诊断日志？进行中的操作会被保留。</p>
              : <p>{confirm === 'revoke' ? '吊销会立即断开设备。再次连接需要重新配对。' : '回滚会重启 Core 并恢复上一个可用版本。'}</p>}
            <div className="agent-actions">
              <button
                type="button"
                className="secondary-button"
                disabled={confirm === 'clear' ? (action.isPending || !hasClearableOperations) : busy}
                onClick={() => action.mutate(confirm)}
              >
                {confirm === 'agent.uninstall' ? '确认卸载' : confirm === 'clear' ? '确认清除' : '确认'}
              </button>
              <button type="button" className="text-button" onClick={() => setConfirm(null)}>取消</button>
            </div>
          </div>
        )}
        {action.isError && <p role="alert">{errorText(action.error)}</p>}
        {data && data.operations.length > 0 && <ul className="agent-list">
          {data.operations.map(op => <li key={op.id}>
            <strong>{operationNames[op.kind]} · {
              op.kind === 'agent.uninstall' && op.state === 'succeeded' ? '节点已接管清理' : operationStates[op.state]
            }</strong>
            <time>{formatDate(op.finished_at ?? op.created_at)}</time>
            {op.kind === 'agent.uninstall' && op.state === 'succeeded' && <span>节点退出后无法回报最终清理结果。</span>}
            {op.kind === 'agent.update' && op.state === 'succeeded' && <span>{op.detail}</span>}
            {(op.state === 'failed' || op.state === 'unknown') && <span>{op.detail}</span>}
            {op.log_available && <a className="text-button" href={agentAPI.logURL(device.id, op.id)}>下载日志</a>}
          </li>)}
        </ul>}
      </section>
    </>
  )
}
