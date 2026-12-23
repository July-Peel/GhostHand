import { useId, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { LoaderCircle } from 'lucide-react'
import { agentAPI, androidInstallerNames, linuxInstallerNames, windowsInstallerNames } from '../agent-api'
import type { AndroidInstallerFile, InstallerFile, LinuxInstallerFile, SSHAuthKind, WindowsInstallerFile } from '../agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from '../api'
import type { Device, Session } from '../api'
import { connections } from '../device-ui'
import { deviceDetailPath, useRouter } from '../app/router'
import { LiquidTabs } from '../components/pin-ui/LiquidTabs'
import { DynamicDropZone } from '../components/pin-ui/DynamicDropZone'

const pairingPlatforms = ['Windows', 'Linux', 'Android', 'SSH'] as const
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }
const windowsInstallerFilesKey = ['pairing', 'windows-files'] as const
const linuxInstallerFilesKey = ['pairing', 'linux-files'] as const
const androidInstallerFilesKey = ['pairing', 'android-files'] as const

/**
 * 生成安装包上传状态与错误信息的唯一键（按平台与文件名隔离，支持多文件并行上传）。
 */
function installerUploadKey(kind: 'windows' | 'linux' | 'android', name: string) {
  return `${kind}:${name}`
}

/**
 * 汇总指定平台当前正在并行上传的文件数量、平均进度与提示文案，供拖拽上传区展示。
 */
function summarizePlatformUploads(
  kind: 'windows' | 'linux' | 'android',
  uploadProgress: Record<string, number>,
  totalSlots: number,
) {
  const prefix = `${kind}:`
  const entries = Object.entries(uploadProgress).filter(([key]) => key.startsWith(prefix))
  const count = entries.length
  const pct = count > 0
    ? Math.round(entries.reduce((sum, [, value]) => sum + value, 0) / count)
    : 0
  const label = count > 1
    ? `正在并行上传 ${count} 个文件`
    : count === 1
      ? `正在上传 ${entries[0][0].slice(prefix.length)}`
      : '正在上传'
  return {
    uploading: count > 0,
    allBusy: count >= totalSlots,
    pct,
    label,
  }
}

/** Standalone Add Device / Pairing page (`/devices/new`, zero `showModal`, Stage 2 §1 & B01). */
export function PairingPage({ session, devices }: { session: Session; devices: Device[] }) {
  const { navigate } = useRouter()
  const client = useQueryClient()
  const pageId = useId()
  const [platform, setPlatform] = useState<typeof pairingPlatforms[number]>('Windows')
  const [confirmRotate, setConfirmRotate] = useState(false)
  const [copied, setCopied] = useState<'key' | 'svc' | 'linux' | null>(null)
  const [uploadError, setUploadError] = useState('')
  const [uploadProgress, setUploadProgress] = useState<Record<string, number>>({})
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({})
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
      setConfirmRotate(false)
      client.setQueryData(['pairing'], data)
    },
  })

  // SSH pairing form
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
      navigate(deviceDetailPath(result.device_id))
    },
  })

  async function copyText(kind: 'key' | 'svc' | 'linux', text: string) {
    try {
      await navigator.clipboard.writeText(text)
      setCopied(kind)
      window.setTimeout(() => setCopied(current => current === kind ? null : current), 1600)
    } catch {
      // Ignore clipboard errors.
    }
  }

  /**
   * 上传单个平台安装包文件，按文件独立维护上传进度与错误，允许多个文件并行上传互不阻塞。
   */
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

  /**
   * 处理通过 Pin-UI DynamicDropZone 拖拽或批量选择的平台安装包文件，按文件名匹配后并发上传。
   */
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
      setUploadError(`未识别的安装文件名：${unmatched.join('、')}。请使用对应平台规定的文件名（${expected.join(' / ')}）。`)
    }
    if (matchedByName.size === 0) return
    await Promise.all(
      Array.from(matchedByName.entries(), ([targetName, file]) => handleUpload(kind, targetName, file)),
    )
  }

  /**
   * 渲染单条安装包文件行：上传期间展示绿色背景进度填充条与百分比状态，非上传态可随时独立触发上传或替换。
   */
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
    const action = saved ? '替换' : '上传'

    const control = uploading ? (
      <span
        className="pairing-file-progress"
        role="progressbar"
        aria-label={`${name} 上传进度`}
        aria-valuenow={pct}
        aria-valuetext={pct === 100 ? '100%，正在保存' : undefined}
      >
        {pct === 100 ? '100% · 保存中' : `${pct}%`}
      </span>
    ) : (
      <label className="secondary-button">
        {action}
        <input
          type="file"
          accept={accept}
          hidden
          onChange={e => {
            const file = e.currentTarget.files?.[0]
            e.currentTarget.value = ''
            if (file) void handleUpload(kind, name, file)
          }}
        />
      </label>
    )

    return (
      <li key={name}>
        {uploading && <div className="pairing-file-fill" aria-hidden="true" style={{ width: `${pct}%` }} />}
        <div className="pairing-file-label">
          <strong>{name}</strong>
          <span aria-live="polite">
            {saved ? `已上传 · ${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : statusLoaded ? '未上传' : '—'}
          </span>
        </div>
        {downloadURL ? (
          <div className="agent-actions">
            {control}
            {saved && <a className="text-button" href={downloadURL} download>下载</a>}
          </div>
        ) : (
          control
        )}
        {rowError && <p role="alert">{rowError}</p>}
      </li>
    )
  }

  const details = pairing.data
  const winReady = winFiles.isSuccess && windowsInstallerNames.every(n => winFiles.data.some(f => f.name === n))
  const linuxReady = linuxFiles.isSuccess && linuxInstallerNames.every(n => linuxFiles.data.some(f => f.name === n))
  const winUploadState = summarizePlatformUploads('windows', uploadProgress, windowsInstallerNames.length)
  const linuxUploadState = summarizePlatformUploads('linux', uploadProgress, linuxInstallerNames.length)
  const androidUploadState = summarizePlatformUploads('android', uploadProgress, androidInstallerNames.length)

  return (
    <div className="page-scroll">
      <div className="page-container">
        <header className="page-header-card">
          <div>
            <h1>接入新设备</h1>
            <p className="settings-hint">支持 Windows / Linux / Android Agent 原生安装接入，或通过 SSH 零客户端接入 Linux 节点。</p>
          </div>
        </header>

        <LiquidTabs
          ariaLabel="设备平台"
          value={platform}
          onChange={setPlatform}
          tabs={pairingPlatforms.map(name => ({ value: name, label: name }))}
        >
          {uploadError && <p className="inline-error" role="alert">{uploadError}</p>}

          {platform === 'Windows' && (
            <section className="agent-section pairing-install">
              <h3>Windows 安装文件与服务命令</h3>
              <DynamicDropZone
                accept=".exe"
                multiple
                disabled={winUploadState.allBusy}
                uploading={winUploadState.uploading}
                uploadPct={winUploadState.pct}
                idleLabel="拖拽或点击上传 Windows 三个 .exe 安装包"
                overLabel="松开即可开始上传"
                uploadingLabel={winUploadState.label}
                doneLabel="安装包上传完成"
                onDrop={files => void handleZoneDrop('windows', files)}
              />
              <ul className="pairing-files">
                {windowsInstallerNames.map(name => renderInstallerRow({
                  kind: 'windows',
                  name,
                  saved: winFiles.data?.find(f => f.name === name),
                  statusLoaded: winFiles.isSuccess,
                  accept: '.exe',
                }))}
              </ul>
              {winReady && details?.windows_install_command ? (
                <>
                  <div className="agent-actions">
                    <strong>PowerShell 一键安装命令</strong>
                    <button type="button" className="text-button" onClick={() => void copyText('svc', details.windows_install_command)}>
                      {copied === 'svc' ? '已复制' : '复制命令'}
                    </button>
                  </div>
                  <pre className="agent-code">{details.windows_install_command}</pre>
                </>
              ) : (
                <p className="settings-hint">上传全部三个 Windows 文件并确保服务端为 HTTPS 即可生成安装命令。</p>
              )}
            </section>
          )}

          {platform === 'Linux' && (
            <section className="agent-section pairing-install">
              <h3>Linux 静态 Core 二进制</h3>
              <DynamicDropZone
                multiple={false}
                disabled={linuxUploadState.allBusy}
                uploading={linuxUploadState.uploading}
                uploadPct={linuxUploadState.pct}
                idleLabel="拖拽或点击上传 Linux ghosthand-core"
                overLabel="松开即可上传 Core"
                uploadingLabel={linuxUploadState.label}
                doneLabel="上传完成"
                onDrop={files => void handleZoneDrop('linux', files)}
              />
              <ul className="pairing-files">
                {linuxInstallerNames.map(name => renderInstallerRow({
                  kind: 'linux',
                  name,
                  saved: linuxFiles.data?.find(f => f.name === name),
                  statusLoaded: linuxFiles.isSuccess,
                }))}
              </ul>
              {linuxReady && details?.linux_install_command && (
                <>
                  <div className="agent-actions">
                    <strong>Linux 一键安装命令</strong>
                    <button type="button" className="text-button" onClick={() => void copyText('linux', details.linux_install_command)}>
                      {copied === 'linux' ? '已复制' : '复制命令'}
                    </button>
                  </div>
                  <pre className="agent-code">{details.linux_install_command}</pre>
                </>
              )}
            </section>
          )}

          {platform === 'Android' && (
            <section className="agent-section pairing-install">
              <div className="android-setup">
                <div className="android-upload">
                  <h3>Android 安装包（ARM64 Root）</h3>
                  <DynamicDropZone
                    multiple
                    disabled={androidUploadState.allBusy}
                    uploading={androidUploadState.uploading}
                    uploadPct={androidUploadState.pct}
                    idleLabel="拖拽或点击上传 APK / 模块 ZIP / Core"
                    overLabel="松开即可开始上传"
                    uploadingLabel={androidUploadState.label}
                    doneLabel="上传完成"
                    onDrop={files => void handleZoneDrop('android', files)}
                  />
                </div>
                <div className="android-scan">
                  <h3>扫码接入</h3>
                  {pairing.isPending || rotate.isPending ? (
                    <p role="status">正在获取接入二维码…</p>
                  ) : pairing.isError ? (
                    <p role="alert">{errorText(pairing.error)} <button type="button" className="text-button" onClick={() => void pairing.refetch()}>重试</button></p>
                  ) : details?.qr_png ? (
                    <div className="android-scan-content">
                      <img className="pairing-qr" alt="Android 设备接入二维码" src={'data:image/png;base64,' + details.qr_png} />
                      <div className="android-scan-steps">
                        <code>{details.server}</code>
                        <p>在手机上打开 GhostHand，点击「扫描接入二维码」。</p>
                        <p>核对控制端地址后，点击「保存配对并上线」。</p>
                        <p className="android-scan-note">二维码含固定接入密钥，请勿分享。</p>
                      </div>
                    </div>
                  ) : (
                    <p role="status">{details?.server.startsWith('https://')
                      ? '二维码暂不可用，请在手机上手动填写下方的控制端地址和接入密钥。'
                      : '请将 GH_PUBLIC_URL 配置为手机可访问的 HTTPS 地址，以启用扫码接入。'}</p>
                  )}
                </div>
              </div>
              <ul className="pairing-files">
                {androidInstallerNames.map(name => renderInstallerRow({
                  kind: 'android',
                  name,
                  saved: androidFiles.data?.find(f => f.name === name),
                  statusLoaded: androidFiles.isSuccess,
                  downloadURL: agentAPI.androidInstallerURL(name),
                }))}
              </ul>
            </section>
          )}

          {platform !== 'SSH' && details && (
            <section className="agent-section">
              <h3>服务端固定接入密钥</h3>
              <div className="settings-model-row">
                <input id={pageId + '-key'} value={details.key} readOnly spellCheck={false} onFocus={e => e.currentTarget.select()} />
                <button type="button" className="secondary-button" onClick={() => void copyText('key', details.key)}>
                  {copied === 'key' ? '已复制' : '复制密钥'}
                </button>
              </div>
              {rotate.isError && <p role="alert">{errorText(rotate.error)}</p>}
              <dl className="agent-kv">
                <dt>控制端地址</dt><dd><code>{details.server}</code></dd>
                {details.fingerprint && <><dt>证书指纹</dt><dd><code>{details.fingerprint}</code></dd></>}
              </dl>
              {!details.managed_by_env && (
                confirmRotate ? (
                  <div className="agent-confirm">
                    <p>重置固定密钥后，旧密钥无法用于新设备接入。确定重置？</p>
                    <div className="agent-actions">
                      <button type="button" className="secondary-button" disabled={rotate.isPending} onClick={() => rotate.mutate()}>确认重置</button>
                      <button type="button" className="text-button" onClick={() => setConfirmRotate(false)}>取消</button>
                    </div>
                  </div>
                ) : (
                  <button type="button" className="secondary-button" onClick={() => setConfirmRotate(true)}>重置固定密钥</button>
                )
              )}
            </section>
          )}

          {platform === 'SSH' && (
            <section className="agent-section pairing-install">
              <h3>SSH 零客户端接入 Linux</h3>
              <p className="settings-hint">注：SSH 接入节点不支持探针监测，添加完成后将跳转至新设备详情页。</p>
              <form className="rdp-form" onSubmit={e => { e.preventDefault(); if (!createSSH.isPending) createSSH.mutate() }}>
                <div className="ssh-form-row equal">
                  <label>设备名称<input value={sshName} onChange={e => setSSHName(e.target.value)} placeholder="例如：内网编译机" maxLength={80} required /></label>
                  <label>设备分组（选填）<input value={sshGroup} onChange={e => setSSHGroup(e.target.value)} placeholder="例如：生产集群" maxLength={80} /></label>
                </div>
                <div className="ssh-form-row">
                  <label>主机地址<input value={sshHost} onChange={e => setSSHHost(e.target.value)} placeholder="192.168.1.50" maxLength={255} required /></label>
                  <label>SSH 端口<input type="number" min={1} max={65535} value={Number.isNaN(sshPort) ? '' : sshPort} onChange={e => setSSHPort(e.target.valueAsNumber)} required /></label>
                </div>
                <div className="ssh-form-row equal">
                  <label>登录用户名<input value={sshUsername} onChange={e => setSSHUsername(e.target.value)} required /></label>
                  <label>认证方式
                    <select value={sshAuthKind} onChange={e => setSSHAuthKind(e.target.value as SSHAuthKind)}>
                      <option value="password">密码认证</option>
                      <option value="private_key">SSH 私钥</option>
                    </select>
                  </label>
                </div>
                {sshAuthKind === 'password' ? (
                  <label>登录密码<input type="password" value={sshSecret} onChange={e => setSSHSecret(e.target.value)} autoComplete="new-password" required /></label>
                ) : (
                  <label>SSH 私钥<textarea rows={4} value={sshSecret} onChange={e => setSSHSecret(e.target.value)} required /></label>
                )}
                <label>
                  SSH 登录发起节点（宿主 Agent）
                  <select value={sshHostAgentID} onChange={e => setSSHHostAgentID(e.target.value)}>
                    <option value="">服务端直接登录</option>
                    {hostAgents.map(agent => (
                      <option key={agent.id} value={agent.id}>
                        {agent.name}（{connections[agent.conn_state]} · {platformLabels[agent.platform]}）
                      </option>
                    ))}
                  </select>
                </label>
                {createSSH.isError && <p className="inline-error" role="alert">{errorText(createSSH.error)}</p>}
                <button type="submit" className="primary-button" disabled={createSSH.isPending || !sshName.trim() || !sshHost.trim() || !sshUsername.trim() || !sshSecret}>
                  {createSSH.isPending ? <><LoaderCircle size={15} className="spin" /> 正在添加…</> : '添加 SSH 设备'}
                </button>
              </form>
            </section>
          )}
        </LiquidTabs>
      </div>
    </div>
  )
}
