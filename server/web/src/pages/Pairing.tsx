import { useId, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { LoaderCircle } from 'lucide-react'
import { agentAPI, androidInstallerNames, linuxInstallerNames, windowsInstallerNames } from '../agent-api'
import type { SSHAuthKind } from '../agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from '../api'
import type { Device, Session } from '../api'
import { connections } from '../device-ui'
import { deviceDetailPath, useRouter } from '../app/router'
import { LiquidTabs } from '../components/pin-ui/LiquidTabs'
import { DynamicDropZone } from '../components/pin-ui/DynamicDropZone'

const pairingPlatforms = ['Windows', 'Linux', 'Android', 'SSH'] as const
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }

/** Standalone Add Device / Pairing page (`/devices/new`, zero `showModal`, Stage 2 §1 & B01). */
export function PairingPage({ session, devices }: { session: Session; devices: Device[] }) {
  const { navigate } = useRouter()
  const client = useQueryClient()
  const pageId = useId()
  const [platform, setPlatform] = useState<typeof pairingPlatforms[number]>('Windows')
  const [confirmRotate, setConfirmRotate] = useState(false)
  const [copied, setCopied] = useState<'key' | 'svc' | 'linux' | null>(null)
  const [uploadError, setUploadError] = useState('')
  const [uploadingName, setUploadingName] = useState('')
  const [uploadPct, setUploadPct] = useState(0)

  const pairing = useQuery({ queryKey: ['pairing'], queryFn: ({ signal }) => agentAPI.getPairing(signal), gcTime: 0 })
  const winFiles = useQuery({ queryKey: ['pairing', 'windows-files'], queryFn: ({ signal }) => agentAPI.windowsInstallerFiles(signal) })
  const linuxFiles = useQuery({ queryKey: ['pairing', 'linux-files'], queryFn: ({ signal }) => agentAPI.linuxInstallerFiles(signal) })
  const androidFiles = useQuery({
    queryKey: ['pairing', 'android-files'],
    queryFn: ({ signal }) => agentAPI.androidInstallerFiles(signal),
    enabled: platform === 'Android',
  })

  const rotate = useMutation({
    mutationFn: () => agentAPI.rotatePairingKey(session.csrf_token),
    onSuccess: data => {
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

  async function handleUpload(kind: 'windows' | 'linux' | 'android', name: string, file: File) {
    setUploadError('')
    setUploadingName(name)
    setUploadPct(0)
    try {
      if (kind === 'windows') {
        await agentAPI.uploadWindowsInstallerFile(name as typeof windowsInstallerNames[number], file, session.csrf_token, setUploadPct)
        await client.invalidateQueries({ queryKey: ['pairing', 'windows-files'] })
      } else if (kind === 'linux') {
        await agentAPI.uploadLinuxInstallerFile(name as typeof linuxInstallerNames[number], file, session.csrf_token, setUploadPct)
        await client.invalidateQueries({ queryKey: ['pairing', 'linux-files'] })
      } else {
        await agentAPI.uploadAndroidInstallerFile(name as typeof androidInstallerNames[number], file, session.csrf_token, setUploadPct)
        await client.invalidateQueries({ queryKey: ['pairing', 'android-files'] })
      }
    } catch (err) {
      setUploadError(errorText(err))
    } finally {
      setUploadingName('')
    }
  }

  /**
   * 处理通过 Pin-UI DynamicDropZone 拖拽或批量选择的平台安装包文件，自动按精确文件名匹配上传。
   */
  async function handleZoneDrop(kind: 'windows' | 'linux' | 'android', files: File[]) {
    if (files.length === 0) return
    const expected = kind === 'windows'
      ? windowsInstallerNames
      : kind === 'linux'
        ? linuxInstallerNames
        : androidInstallerNames
    const unmatched: string[] = []
    for (const file of files) {
      const targetName = kind === 'linux'
        ? linuxInstallerNames[0]
        : expected.find(name => name.toLowerCase() === file.name.toLowerCase())
      if (!targetName) {
        unmatched.push(file.name)
        continue
      }
      await handleUpload(kind, targetName, file)
    }
    if (unmatched.length > 0) {
      setUploadError(`未识别的安装文件名：${unmatched.join('、')}。请使用对应平台规定的文件名（${expected.join(' / ')}）。`)
    }
  }

  const details = pairing.data
  const winReady = winFiles.isSuccess && windowsInstallerNames.every(n => winFiles.data.some(f => f.name === n))
  const linuxReady = linuxFiles.isSuccess && linuxInstallerNames.every(n => linuxFiles.data.some(f => f.name === n))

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
                disabled={Boolean(uploadingName)}
                uploading={Boolean(uploadingName)}
                uploadPct={uploadPct}
                idleLabel="拖拽或点击上传 Windows 三个 .exe 安装包"
                overLabel="松开即可开始上传"
                uploadingLabel={uploadingName ? `正在上传 ${uploadingName}` : '正在上传'}
                doneLabel="安装包上传完成"
                onDrop={files => void handleZoneDrop('windows', files)}
              />
              <ul className="pairing-files">
                {windowsInstallerNames.map(name => {
                  const saved = winFiles.data?.find(f => f.name === name)
                  return (
                    <li key={name}>
                      <div className="pairing-file-label">
                        <strong>{name}</strong>
                        <span>{saved ? `已上传 · ${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : '未上传'}</span>
                      </div>
                      <label className="secondary-button">
                        {uploadingName === name ? `上传 ${uploadPct}%` : saved ? '替换' : '上传'}
                        <input
                          type="file"
                          accept=".exe"
                          hidden
                          disabled={Boolean(uploadingName)}
                          onChange={e => {
                            const file = e.currentTarget.files?.[0]
                            e.currentTarget.value = ''
                            if (file) void handleUpload('windows', name, file)
                          }}
                        />
                      </label>
                    </li>
                  )
                })}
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
                disabled={Boolean(uploadingName)}
                uploading={Boolean(uploadingName)}
                uploadPct={uploadPct}
                idleLabel="拖拽或点击上传 Linux ghosthand-core"
                overLabel="松开即可上传 Core"
                uploadingLabel={uploadingName ? `正在上传 ${uploadingName}` : '正在上传'}
                doneLabel="上传完成"
                onDrop={files => void handleZoneDrop('linux', files)}
              />
              <ul className="pairing-files">
                {linuxInstallerNames.map(name => {
                  const saved = linuxFiles.data?.find(f => f.name === name)
                  return (
                    <li key={name}>
                      <div className="pairing-file-label">
                        <strong>{name}</strong>
                        <span>{saved ? `已上传 · ${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : '未上传'}</span>
                      </div>
                      <label className="secondary-button">
                        {uploadingName === name ? `上传 ${uploadPct}%` : saved ? '替换' : '上传'}
                        <input
                          type="file"
                          hidden
                          disabled={Boolean(uploadingName)}
                          onChange={e => {
                            const file = e.currentTarget.files?.[0]
                            e.currentTarget.value = ''
                            if (file) void handleUpload('linux', name, file)
                          }}
                        />
                      </label>
                    </li>
                  )
                })}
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
              <h3>Android 安装包（ARM64 Root）</h3>
              <DynamicDropZone
                multiple
                disabled={Boolean(uploadingName)}
                uploading={Boolean(uploadingName)}
                uploadPct={uploadPct}
                idleLabel="拖拽或点击上传 APK / 模块 ZIP / Core"
                overLabel="松开即可开始上传"
                uploadingLabel={uploadingName ? `正在上传 ${uploadingName}` : '正在上传'}
                doneLabel="上传完成"
                onDrop={files => void handleZoneDrop('android', files)}
              />
              <ul className="pairing-files">
                {androidInstallerNames.map(name => {
                  const saved = androidFiles.data?.find(f => f.name === name)
                  return (
                    <li key={name}>
                      <div className="pairing-file-label">
                        <strong>{name}</strong>
                        <span>{saved ? `已上传 · ${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : '未上传'}</span>
                      </div>
                      <div className="agent-actions">
                        <label className="secondary-button">
                          {uploadingName === name ? `上传 ${uploadPct}%` : saved ? '替换' : '上传'}
                          <input
                            type="file"
                            hidden
                            disabled={Boolean(uploadingName)}
                            onChange={e => {
                              const file = e.currentTarget.files?.[0]
                              e.currentTarget.value = ''
                              if (file) void handleUpload('android', name, file)
                            }}
                          />
                        </label>
                        {saved && <a className="text-button" href={agentAPI.androidInstallerURL(name)} download>下载</a>}
                      </div>
                    </li>
                  )
                })}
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
              {details.qr_png && <img className="pairing-qr" alt="设备接入二维码" src={'data:image/png;base64,' + details.qr_png} />}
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
