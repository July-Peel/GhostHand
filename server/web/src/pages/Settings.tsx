import { useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Activity, Bot, HardDrive, KeyRound, Music2, Palette, Plug } from 'lucide-react'
import { api, devicesKey, errorText, settingsKey } from '../api'
import type { Session, SystemSettings } from '../api'
import { NewPasswordFields, SecurityEvents, validateNewPassword } from '../security'
import { AudioSettings } from '../audio-settings'
import { ProbePresetSettings } from '../components/probe/ProbePresetSettings'
import { AppearanceSettings } from '../components/settings/AppearanceSettings'
import { settingsPath, useRouter } from '../app/router'
import type { SettingsSection } from '../app/router'
import { notifications } from '../ui/Toast'
import {
  MfAlert,
  MfButton,
  MfCopyButton,
  MfInput,
  MfPasswordInput,
  MfSelect,
  MfSpinner,
  MfTextarea,
} from '../ui/Primitives'

const SECTIONS: { value: SettingsSection; label: string; icon: React.ReactNode }[] = [
  { value: 'appearance', label: '外观与主题', icon: <Palette size={14} /> },
  { value: 'model', label: '模型', icon: <Bot size={14} /> },
  { value: 'storage', label: 'WebDAV', icon: <HardDrive size={14} /> },
  { value: 'security', label: '安全', icon: <KeyRound size={14} /> },
  { value: 'mcp', label: 'MCP', icon: <Plug size={14} /> },
  { value: 'audio', label: '音频', icon: <Music2 size={14} /> },
  { value: 'probe', label: '探针库', icon: <Activity size={14} /> },
]

export function SettingsPage({
  section,
  session,
  onPasswordChanged,
  onToggleMock,
}: {
  section: SettingsSection
  session: Session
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
    return registerGuard(() => window.confirm('有未保存的修改，确定离开？'))
  }, [dirty, registerGuard])

  const query = useQuery({
    queryKey: settingsKey,
    queryFn: ({ signal }) => api.settings(signal),
    refetchOnWindowFocus: false,
    gcTime: 0,
    enabled: section === 'storage' || section === 'model',
  })

  return (
    <div className="mx-auto max-w-[1040px] px-4 sm:px-7 py-5 sm:py-6 flex flex-col gap-4">
      <div className="flex items-center justify-between gap-3">
        <h1 className="m-0 text-[20px] font-bold tracking-[-0.3px]" style={{ color: 'var(--mf-ink)' }}>
          系统设置
        </h1>
      </div>

      {/* Maofan Capsule Tabs */}
      <div className="overflow-x-auto pb-1">
        <div className="mf-tabs" role="tablist">
          {SECTIONS.map(item => (
            <button
              key={item.value}
              type="button"
              role="tab"
              aria-selected={section === item.value}
              className={`mf-tab-btn ${section === item.value ? 'is-active' : ''}`}
              onClick={() => navigate(settingsPath(item.value))}
            >
              {item.icon}
              <span>{item.label}</span>
            </button>
          ))}
        </div>
      </div>

      <div className="mf-card">
        {section === 'appearance' && <AppearanceSettings csrf={session.csrf_token} />}
        {section === 'security' && (
          <div className="flex flex-col gap-6">
            <PasswordForm token={session.csrf_token} onChanged={onPasswordChanged} onDirty={setDirty} />
            <hr className="border-0 border-t m-0" style={{ borderColor: 'var(--mf-border)' }} />
            <SecurityEvents />
          </div>
        )}
        {section === 'mcp' && <MCPForm csrf={session.csrf_token} />}
        {section === 'audio' && <AudioSettings csrf={session.csrf_token} onDirty={setDirty} />}
        {section === 'probe' && (
          <ProbePresetSettings
            csrf={session.csrf_token}
            onDirty={setDirty}
            onToggleMock={onToggleMock}
          />
        )}
        {(section === 'storage' || section === 'model') && !query.data && (
          query.isPending ? (
            <div className="flex justify-center py-10"><MfSpinner size={20} /></div>
          ) : (
            <MfAlert tone="danger">
              <div className="flex items-center justify-between gap-2">
                <span>{errorText(query.error)}</span>
                <MfButton size="xs" onClick={() => void query.refetch()}>重试</MfButton>
              </div>
            </MfAlert>
          )
        )}
        {section === 'storage' && query.data && (
          <WebDAVForm initial={query.data.webdav} token={session.csrf_token} onDirty={setDirty} />
        )}
        {section === 'model' && query.data && (
          <ModelForm initial={query.data.llm} token={session.csrf_token} onDirty={setDirty} />
        )}
      </div>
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
      notifications.show({ message: token ? '已生成新令牌' : '令牌已撤销', color: 'teal' })
    },
    gcTime: 0,
  })
  const active = Boolean(status.data?.created_at)
  const endpoint = new URL('/api/mcp', window.location.origin).href

  return (
    <div className="flex flex-col gap-3.5 max-w-[640px]">
      <div className="text-[14.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>MCP 访问令牌</div>
      <div className="flex items-end gap-2">
        <div className="flex-1 min-w-0">
          <MfInput label="Endpoint" readOnly value={endpoint} style={{ fontFamily: 'var(--mf-mono)' }} />
        </div>
        <MfCopyButton value={endpoint} />
      </div>

      {status.isPending && <MfSpinner size={16} />}
      {status.isError && <MfAlert tone="danger">{errorText(status.error)}</MfAlert>}
      {status.isSuccess && (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
          {active ? '令牌已启用' : '尚未生成令牌'}
        </div>
      )}

      {issued && (
        <div className="flex items-end gap-2">
          <div className="flex-1 min-w-0">
            <MfInput label="新令牌（仅显示一次）" readOnly value={issued} style={{ fontFamily: 'var(--mf-mono)' }} />
          </div>
          <MfCopyButton value={issued} variant="primary" />
        </div>
      )}

      {change.isError && <MfAlert tone="danger">{errorText(change.error)}</MfAlert>}

      <div className="flex items-center gap-2 pt-1">
        <MfButton
          variant="primary"
          size="sm"
          loading={change.isPending && change.variables === 'issue'}
          disabled={!status.isSuccess}
          onClick={() => change.mutate('issue')}
        >
          {active ? '重新生成' : '生成令牌'}
        </MfButton>
        {active && (
          <MfButton
            variant="danger"
            size="sm"
            loading={change.isPending && change.variables === 'revoke'}
            onClick={() => change.mutate('revoke')}
          >
            撤销
          </MfButton>
        )}
      </div>
    </div>
  )
}

function PasswordForm({ token, onChanged, onDirty }: { token: string; onChanged: () => void; onDirty: (d: boolean) => void }) {
  const [current, setCurrent] = useState('')
  const [nextPw, setNextPw] = useState('')
  const [confirmPw, setConfirmPw] = useState('')
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (pending) return
    const issue = validateNewPassword(nextPw, confirmPw)
    if (issue) {
      setError(issue)
      return
    }
    setPending(true)
    setError('')
    try {
      await api.changePassword(current, nextPw, token)
      onDirty(false)
      onChanged()
    } catch (failure) {
      setError(errorText(failure))
    } finally {
      setPending(false)
    }
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-3.5 max-w-[440px]">
      <div className="text-[14.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>修改访问密码</div>
      <MfPasswordInput
        label="当前密码"
        autoComplete="current-password"
        maxLength={256}
        required
        disabled={pending}
        value={current}
        onChange={e => { setCurrent(e.currentTarget.value); onDirty(true) }}
      />
      <NewPasswordFields
        password={nextPw}
        confirm={confirmPw}
        disabled={pending}
        onPassword={value => { setNextPw(value); onDirty(true) }}
        onConfirm={value => { setConfirmPw(value); onDirty(true) }}
      />
      <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
        修改后，所有浏览器会话和 MCP 令牌将失效。
      </div>
      {error && <MfAlert tone="danger">{error}</MfAlert>}
      <div>
        <MfButton type="submit" variant="primary" loading={pending}>修改密码</MfButton>
      </div>
    </form>
  )
}

function WebDAVForm({ initial, token, onDirty }: { initial: SystemSettings['webdav']; token: string; onDirty: (d: boolean) => void }) {
  const [url, setURL] = useState(initial.url)
  const [username, setUsername] = useState(initial.username)
  const [password, setPassword] = useState(initial.password)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (pending) return
    const endpoint = url.trim()
    setPending(true)
    setError('')
    try {
      await api.saveWebDAV(endpoint, endpoint ? username.trim() : '', endpoint ? password : '', token)
      setURL(endpoint)
      setUsername(endpoint ? username.trim() : '')
      if (!endpoint) setPassword('')
      onDirty(false)
      notifications.show({ message: 'WebDAV 设置已保存', color: 'teal' })
    } catch (failure) {
      setError(errorText(failure))
    } finally {
      setPending(false)
    }
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-3.5 max-w-[540px]">
      <div className="text-[14.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>WebDAV 存储</div>
      <MfInput label="WebDAV 地址" type="url" value={url} disabled={pending} placeholder="https://nas.example.com/dav/" maxLength={2048} onChange={e => { setURL(e.currentTarget.value); onDirty(true) }} />
      <MfInput label="用户名" value={username} disabled={pending} autoComplete="off" maxLength={256} onChange={e => { setUsername(e.currentTarget.value); onDirty(true) }} />
      <MfInput label="密码" value={password} disabled={pending} autoComplete="off" maxLength={4096} onChange={e => { setPassword(e.currentTarget.value); onDirty(true) }} />
      {error && <MfAlert tone="danger">{error}</MfAlert>}
      <div>
        <MfButton type="submit" variant="primary" loading={pending}>保存</MfButton>
      </div>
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
  const [error, setError] = useState('')

  async function fetchModels() {
    const endpoint = url.trim()
    if (!endpoint || pending) return
    setPending('list')
    setError('')
    try {
      const { models: available } = await api.listModels(endpoint, key, token)
      setModels(available)
      setModel(previous => available.includes(previous) ? previous : '')
      if (available.length === 0) setError('接口未返回可选模型。')
      else notifications.show({ message: `已获取 ${available.length} 个模型`, color: 'teal' })
    } catch (failure) {
      setError(errorText(failure))
    } finally {
      setPending(null)
    }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (pending) return
    const endpoint = url.trim()
    const threshold = Number(compactThreshold)
    if (!Number.isInteger(threshold) || (threshold !== 0 && (threshold < 20000 || threshold > 200000))) {
      setError('自动压缩阈值须为 20000–200000（或 0 关闭）。')
      return
    }
    const maxSteps = Number(maxBrainSteps)
    if (!Number.isInteger(maxSteps) || maxSteps < 1 || maxSteps > 999) {
      setError('最大推理步数须为 1–999。')
      return
    }
    setPending('save')
    setError('')
    try {
      const custom = instructions.trim()
      await api.saveLLM(endpoint, endpoint ? model : '', endpoint ? key : '', custom === initial.default_instructions ? '' : custom, threshold, maxSteps, token)
      setURL(endpoint)
      setInstructions(custom || initial.default_instructions)
      if (!endpoint) { setKey(''); setModel(''); setModels(null) }
      onDirty(false)
      void client.invalidateQueries({ queryKey: settingsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
      notifications.show({ message: '模型设置已保存', color: 'teal' })
    } catch (failure) {
      setError(errorText(failure))
    } finally {
      setPending(null)
    }
  }

  const modelOptions = models
    ? models.map(id => ({ value: id, label: id }))
    : model ? [{ value: model, label: model }] : []

  return (
    <form onSubmit={submit} className="flex flex-col gap-3.5">
      <div className="text-[14.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>OpenAI Responses 接口</div>
      <MfInput label="API Base URL" type="url" placeholder="https://api.openai.com/v1" disabled={pending !== null} maxLength={2048} value={url} onChange={e => { setURL(e.currentTarget.value); setModels(null); onDirty(true) }} />
      <MfInput label="API Key" autoComplete="off" disabled={pending !== null} maxLength={4096} value={key} onChange={e => { setKey(e.currentTarget.value); setModels(null); onDirty(true) }} />
      <div className="flex items-end gap-2">
        <div className="flex-1 min-w-0">
          <MfSelect
            label="模型"
            placeholder={models ? '选择模型' : '先获取模型列表'}
            options={modelOptions}
            value={model}
            disabled={pending !== null}
            onChange={e => { setModel(e.currentTarget.value); onDirty(true) }}
          />
        </div>
        <MfButton loading={pending === 'list'} disabled={!url.trim() || pending !== null} onClick={() => void fetchModels()}>
          获取模型
        </MfButton>
      </div>

      <MfTextarea
        label="系统提示词"
        rows={6}
        maxLength={16000}
        disabled={pending !== null}
        value={instructions}
        onChange={e => { setInstructions(e.currentTarget.value); onDirty(true) }}
        rightAction={
          <MfButton size="xs" variant="ghost" onClick={() => { setInstructions(initial.default_instructions); onDirty(true) }}>
            恢复默认
          </MfButton>
        }
      />

      <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <MfInput label="自动压缩阈值 (Tokens)" type="number" min={0} max={200000} disabled={pending !== null} value={compactThreshold} onChange={e => { setCompactThreshold(e.currentTarget.value); onDirty(true) }} />
        <MfInput label="最大推理步数" type="number" min={1} max={999} disabled={pending !== null} value={maxBrainSteps} onChange={e => { setMaxBrainSteps(e.currentTarget.value); onDirty(true) }} />
      </div>

      {error && <MfAlert tone="danger">{error}</MfAlert>}

      <div>
        <MfButton type="submit" variant="primary" loading={pending === 'save'} disabled={pending !== null}>保存</MfButton>
      </div>
    </form>
  )
}
