import { useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Activity, Bot, HardDrive, KeyRound, Music2, Plug } from 'lucide-react'
import { api, devicesKey, errorText, settingsKey } from '../api'
import type { Session, SystemSettings } from '../api'
import { AudioSettings } from '../audio-settings'
import { SelectionList } from '../components/pin-ui/SelectionList'
import { ThemeSwitch } from '../components/pin-ui/ThemeSwitch'
import type { SelectionListItem, ThemeMode } from '../components/pin-ui/models'
import { settingsPath, useRouter } from '../app/router'
import type { SettingsSection } from '../app/router'
import { isDevMockEnabled, setDevMockEnabled } from '../mocks/probes'

const SECTIONS: SelectionListItem<SettingsSection>[] = [
  { value: 'model', label: '模型接口', accent: '#6366f1', dark: '#312e81', activeText: '#ffffff', icon: <Bot size={14} aria-hidden="true" /> },
  { value: 'storage', label: 'WebDAV 存储', accent: '#0ea5e9', dark: '#0c4a6e', activeText: '#ffffff', icon: <HardDrive size={14} aria-hidden="true" /> },
  { value: 'account', label: '账号与主题', accent: '#f59e0b', dark: '#78350f', activeText: '#1f1300', icon: <KeyRound size={14} aria-hidden="true" /> },
  { value: 'mcp', label: 'MCP 令牌', accent: '#10b981', dark: '#064e3b', activeText: '#ffffff', icon: <Plug size={14} aria-hidden="true" /> },
  { value: 'audio', label: '音频与语音', accent: '#ec4899', dark: '#831843', activeText: '#ffffff', icon: <Music2 size={14} aria-hidden="true" /> },
  { value: 'probe', label: '网络探针', accent: '#8b5cf6', dark: '#4c1d95', activeText: '#ffffff', icon: <Activity size={14} aria-hidden="true" /> },
]

type Feedback = { ok: boolean; text: string }

/** Standalone routed Settings page (`/settings/:section`, zero `showModal`, dirty-form guard). */
export function SettingsPage({
  section,
  session,
  theme,
  onThemeChange,
  onPasswordChanged,
  onToggleMock,
}: {
  section: SettingsSection
  session: Session
  theme?: ThemeMode
  onThemeChange?: (next: ThemeMode) => void
  onPasswordChanged: () => void
  onToggleMock: () => void
}) {
  const { navigate, registerGuard } = useRouter()
  const [dirty, setDirty] = useState(false)

  useEffect(() => {
    setDirty(false)
  }, [section])

  useEffect(() => {
    if (!dirty) return
    return registerGuard(() => window.confirm('当前设置表单有未保存的更改，确定离开此页面吗？'))
  }, [dirty, registerGuard])

  const query = useQuery({
    queryKey: settingsKey,
    queryFn: ({ signal }) => api.settings(signal),
    refetchOnWindowFocus: false,
    gcTime: 0,
    enabled: section === 'storage' || section === 'model',
  })

  return (
    <div className="page-scroll">
      <div className="page-container">
        <header className="page-header-card">
          <div>
            <h1>系统设置</h1>
            <p className="settings-hint">独立配置页面；所有表单按分类独立保存，不回填或持久化敏感凭据至浏览器本地。</p>
          </div>
        </header>

        <div className="settings-page-layout">
          <aside className="settings-side-nav" aria-label="设置分类">
            <SelectionList
              compact
              label="设置分类"
              value={section}
              onChange={next => navigate(settingsPath(next))}
              items={SECTIONS}
            />
          </aside>

          <div className="page-section-card settings-page-body">
            {section === 'account' && (
              <>
                {onThemeChange && (
                  <div className="settings-form">
                    <h3>界面主题与物理切换动效（Pin-UI ThemeSwitch）</h3>
                    <p className="settings-hint">支持水滴、细雨与烟花三种原生 Pin-UI 主题过渡动效，点击中间图标即可切换全局浅色/深色模式。</p>
                    <ThemeSwitch theme={theme} onThemeChange={onThemeChange} />
                  </div>
                )}
                <PasswordForm token={session.csrf_token} onChanged={onPasswordChanged} onDirty={setDirty} />
              </>
            )}
            {section === 'mcp' && <MCPForm csrf={session.csrf_token} />}
            {section === 'audio' && <AudioSettings csrf={session.csrf_token} onDirty={setDirty} />}
            {section === 'probe' && <ProbeGlobalSettings onToggleMock={onToggleMock} />}
            {(section === 'storage' || section === 'model') && !query.data && (
              query.isPending
                ? <p className="settings-hint" role="status">正在读取设置…</p>
                : <p className="inline-error" role="alert">{errorText(query.error)} <button type="button" className="text-button" onClick={() => void query.refetch()}>重试</button></p>
            )}
            {section === 'storage' && query.data && (
              <WebDAVForm initial={query.data.webdav} token={session.csrf_token} onDirty={setDirty} />
            )}
            {section === 'model' && query.data && (
              <ModelForm initial={query.data.llm} token={session.csrf_token} onDirty={setDirty} />
            )}
          </div>
        </div>
      </div>
    </div>
  )
}

function ProbeGlobalSettings({ onToggleMock }: { onToggleMock: () => void }) {
  const [mockOn, setMockOn] = useState(isDevMockEnabled)
  return (
    <div className="settings-form">
      <h3>网络探针全局说明</h3>
      <p className="settings-hint">
        GhostHand 2.0 探针以单设备为边界管理监测目标，默认关闭；只有管理员明确开启并保存目标后，才由设备 Core 在其所在网络发起 TCP 建连测量。
      </p>
      <dl className="details-list">
        <div><dt>默认检测周期</dt><dd>15 秒（可配置范围 5–3600 秒）</dd></div>
        <div><dt>默认连接超时</dt><dd>2000 毫秒（可配置范围 250–10000 毫秒）</dd></div>
        <div><dt>默认统计口径</dt><dd>仅统计 TCP 建连超时率（丢包参考）与连接失败率，DNS/本地错误单列</dd></div>
        <div><dt>SSH 设备策略</dt><dd>直连与中转 SSH 均禁止开启探针</dd></div>
      </dl>
      {import.meta.env.DEV && (
        <label className="target-editor-checkbox">
          <input
            type="checkbox"
            checked={mockOn}
            onChange={e => {
              const next = e.target.checked
              setMockOn(next)
              setDevMockEnabled(next)
              onToggleMock()
            }}
          />
          <span>开发模式：启用 2.0 同构 Mock 夹具（生产构建自动禁用）</span>
        </label>
      )}
    </div>
  )
}

function MCPForm({ csrf }: { csrf: string }) {
  const key = ['mcp-token-status'] as const
  const client = useQueryClient()
  const status = useQuery({ queryKey: key, queryFn: ({ signal }) => api.mcpTokenStatus(signal), gcTime: 0 })
  const [issued, setIssued] = useState('')
  const change = useMutation({
    mutationFn: (action: 'issue' | 'revoke') => api.changeMCPToken(action, csrf),
    onMutate: () => setIssued(''),
    onSuccess: ({ created_at, token }) => {
      setIssued(token ?? '')
      client.setQueryData(key, { created_at })
    },
    gcTime: 0,
  })
  const active = Boolean(status.data?.created_at)

  return (
    <div className="settings-form">
      <h3>MCP 访问令牌</h3>
      <p className="settings-hint">外部 MCP 客户端可通过此令牌调用设备工具。</p>
      <label>Streamable HTTP 地址<input readOnly value={new URL('/api/mcp', window.location.origin).href} /></label>
      {status.isPending && <p className="settings-hint" role="status">正在读取令牌状态…</p>}
      {status.isError && <p className="inline-error" role="alert">{errorText(status.error)}</p>}
      {status.isSuccess && <p className="settings-hint" role="status">{active ? '令牌已启用。重新生成会使旧令牌失效。' : '尚未生成令牌。'}</p>}
      {issued && (
        <label>新令牌（仅显示一次）
          <input value={issued} readOnly autoComplete="off" spellCheck={false} onFocus={e => e.currentTarget.select()} />
        </label>
      )}
      {change.isError && <p className="inline-error" role="alert">{errorText(change.error)}</p>}
      <div className="settings-model-row">
        <button className="primary-button" type="button" disabled={change.isPending || !status.isSuccess} onClick={() => change.mutate('issue')}>
          {active ? '重新生成令牌' : '生成令牌'}
        </button>
        {active && <button className="secondary-button" type="button" disabled={change.isPending} onClick={() => change.mutate('revoke')}>撤销令牌</button>}
      </div>
    </div>
  )
}

function PasswordForm({ token, onChanged, onDirty }: { token: string; onChanged: () => void; onDirty: (d: boolean) => void }) {
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (pending) return
    const fields = new FormData(event.currentTarget)
    const current = String(fields.get('current_password'))
    const password = String(fields.get('new_password'))
    if (password !== fields.get('confirm_password')) {
      setError('两次输入的新密码不一致。')
      return
    }
    setPending(true)
    setError('')
    try {
      await api.changePassword(current, password, token)
      onDirty(false)
      onChanged()
    } catch (failure) {
      setError(errorText(failure))
    } finally {
      setPending(false)
    }
  }

  return (
    <form className="settings-form" onSubmit={submit} onChange={() => onDirty(true)}>
      <h3>修改管理员密码</h3>
      <p className="settings-hint">至少 12 个字符。修改后，所有会话都需要重新登录。</p>
      <fieldset disabled={pending}>
        <label>当前密码<input name="current_password" type="password" autoComplete="current-password" maxLength={256} required /></label>
        <label>新密码<input name="new_password" type="password" autoComplete="new-password" minLength={12} maxLength={256} required /></label>
        <label>确认新密码<input name="confirm_password" type="password" autoComplete="new-password" minLength={12} maxLength={256} required /></label>
      </fieldset>
      {error && <p className="inline-error" role="alert">{error}</p>}
      <button className="primary-button" type="submit" disabled={pending}>{pending ? '正在修改…' : '修改密码'}</button>
    </form>
  )
}

function WebDAVForm({ initial, token, onDirty }: { initial: SystemSettings['webdav']; token: string; onDirty: (d: boolean) => void }) {
  const [url, setURL] = useState(initial.url)
  const [username, setUsername] = useState(initial.username)
  const [password, setPassword] = useState(initial.password)
  const [pending, setPending] = useState(false)
  const [feedback, setFeedback] = useState<Feedback | null>(null)

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (pending) return
    const endpoint = url.trim()
    setPending(true)
    setFeedback(null)
    try {
      await api.saveWebDAV(endpoint, endpoint ? username.trim() : '', endpoint ? password : '', token)
      setURL(endpoint)
      setUsername(endpoint ? username.trim() : '')
      if (!endpoint) setPassword('')
      onDirty(false)
      setFeedback({ ok: true, text: '设置已保存。' })
    } catch (failure) {
      setFeedback({ ok: false, text: errorText(failure) })
    } finally {
      setPending(false)
    }
  }

  return (
    <form className="settings-form" onSubmit={submit}>
      <h3>WebDAV 存储</h3>
      <fieldset disabled={pending}>
        <label>WebDAV 地址<input type="url" value={url} onChange={e => { setURL(e.target.value); onDirty(true) }} placeholder="https://nas.example.com/remote.php/dav/files/user/" spellCheck={false} maxLength={2048} /></label>
        <label>用户名<input value={username} onChange={e => { setUsername(e.target.value); onDirty(true) }} autoComplete="off" maxLength={256} /></label>
        <label>密码<input type="text" value={password} onChange={e => { setPassword(e.target.value); onDirty(true) }} autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={4096} /></label>
      </fieldset>
      {feedback && <p className={feedback.ok ? 'settings-saved' : 'inline-error'} role={feedback.ok ? 'status' : 'alert'}>{feedback.text}</p>}
      <button className="primary-button" type="submit" disabled={pending}>{pending ? '保存中…' : '保存设置'}</button>
    </form>
  )
}

function ModelForm({ initial, token, onDirty }: { initial: SystemSettings['llm']; token: string; onDirty: (d: boolean) => void }) {
  const client = useQueryClient()
  const [url, setURL] = useState(initial.base_url)
  const [key, setKey] = useState(initial.api_key)
  const [model, setModel] = useState(initial.model)
  const [instructions, setInstructions] = useState(initial.instructions)
  const [compactThreshold, setCompactThreshold] = useState(String(initial.compact_threshold))
  const [maxBrainSteps, setMaxBrainSteps] = useState(String(initial.max_brain_steps ?? 188))
  const [models, setModels] = useState<string[] | null>(null)
  const [pending, setPending] = useState<'list' | 'save' | null>(null)
  const [feedback, setFeedback] = useState<Feedback | null>(null)

  async function fetchModels() {
    const endpoint = url.trim()
    if (!endpoint || pending) return
    setPending('list')
    setFeedback(null)
    try {
      const { models: available } = await api.listModels(endpoint, key, token)
      setModels(available)
      setModel(previous => available.includes(previous) ? previous : '')
      setFeedback(available.length === 0 ? { ok: false, text: '模型接口未返回可选模型。' } : { ok: true, text: `已获取 ${available.length} 个模型。` })
    } catch (failure) {
      setFeedback({ ok: false, text: errorText(failure) })
    } finally {
      setPending(null)
    }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (pending) return
    const endpoint = url.trim()
    const threshold = Number(compactThreshold)
    if (!compactThreshold || !Number.isInteger(threshold) || (threshold !== 0 && (threshold < 20000 || threshold > 200000))) {
      setFeedback({ ok: false, text: '自动压缩阈值须为 20000 至 200000 Tokens，填 0 可关闭。' })
      return
    }
    const maxSteps = Number(maxBrainSteps)
    if (!maxBrainSteps.trim() || !Number.isInteger(maxSteps) || maxSteps < 1 || maxSteps > 999) {
      setFeedback({ ok: false, text: '最大推理步数须为 1 至 999 的整数。' })
      return
    }
    setPending('save')
    setFeedback(null)
    try {
      const custom = instructions.trim()
      await api.saveLLM(endpoint, endpoint ? model : '', endpoint ? key : '', custom === initial.default_instructions ? '' : custom, threshold, maxSteps, token)
      setURL(endpoint)
      setInstructions(custom || initial.default_instructions)
      if (!endpoint) { setKey(''); setModel(''); setModels(null) }
      onDirty(false)
      void client.invalidateQueries({ queryKey: settingsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
      setFeedback({ ok: true, text: '设置已保存。' })
    } catch (failure) {
      setFeedback({ ok: false, text: errorText(failure) })
    } finally {
      setPending(null)
    }
  }

  return (
    <form className="settings-form" onSubmit={submit}>
      <h3>OpenAI Responses 模型接口</h3>
      <fieldset disabled={pending !== null}>
        <label>API Base URL<input type="url" value={url} placeholder="https://api.openai.com/v1" onChange={e => { setURL(e.target.value); setModels(null); onDirty(true) }} spellCheck={false} maxLength={2048} /></label>
        <label>API Key<input type="text" value={key} onChange={e => { setKey(e.target.value); setModels(null); onDirty(true) }} autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={4096} /></label>
        <div className="settings-model-row">
          <label>
            模型
            <select value={model} required={url.trim() !== ''} onChange={e => { setModel(e.target.value); onDirty(true) }}>
              <option value="">{models ? '请选择模型' : '先获取模型列表'}</option>
              {models === null && model && <option value={model}>{model}</option>}
              {models?.map(id => <option key={id} value={id}>{id}</option>)}
            </select>
          </label>
          <button type="button" className="secondary-button" disabled={!url.trim() || pending !== null} onClick={() => void fetchModels()}>
            {pending === 'list' ? '获取中…' : '获取模型'}
          </button>
        </div>
        <label>系统提示词（Instructions）<textarea rows={8} maxLength={16000} value={instructions} spellCheck={false} onChange={e => { setInstructions(e.target.value); onDirty(true) }} /></label>
        <button type="button" className="secondary-button settings-reset-prompt" onClick={() => { setInstructions(initial.default_instructions); onDirty(true) }}>恢复默认提示词</button>
        <label>自动压缩阈值（Tokens）<input type="number" min={0} max={200000} step={1} required value={compactThreshold} onChange={e => { setCompactThreshold(e.target.value); onDirty(true) }} /></label>
        <label>最大推理步数（轮）<input type="number" min={1} max={999} step={1} required value={maxBrainSteps} onChange={e => { setMaxBrainSteps(e.target.value); onDirty(true) }} /></label>
        <p className="settings-hint">单次 AI 任务最多执行的模型推理轮数，范围 1 至 999，默认 188。同一轮内的多个工具调用共用一个推理步。</p>
      </fieldset>
      {feedback && <p className={feedback.ok ? 'settings-saved' : 'inline-error'} role={feedback.ok ? 'status' : 'alert'}>{feedback.text}</p>}
      <button className="primary-button" type="submit" disabled={pending !== null}>{pending === 'save' ? '保存中…' : '保存设置'}</button>
    </form>
  )
}
