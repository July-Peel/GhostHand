import { useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Alert,
  Box,
  Button,
  Card,
  Center,
  Container,
  CopyButton,
  Divider,
  Group,
  Loader,
  NumberInput,
  PasswordInput,
  SegmentedControl,
  Select,
  SimpleGrid,
  Stack,
  Tabs,
  Text,
  Textarea,
  TextInput,
  Title,
  useMantineColorScheme,
} from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { Activity, Bot, Check, Copy, HardDrive, KeyRound, Music2, Plug } from 'lucide-react'
import { api, devicesKey, errorText, settingsKey } from '../api'
import type { Session, SystemSettings } from '../api'
import { NewPasswordFields, SecurityEvents, validateNewPassword } from '../security'
import { AudioSettings } from '../audio-settings'
import { ProbePresetSettings } from '../components/probe/ProbePresetSettings'
import { settingsPath, useRouter } from '../app/router'
import type { SettingsSection } from '../app/router'

const SECTIONS: { value: SettingsSection; label: string; icon: React.ReactNode }[] = [
  { value: 'model', label: '模型', icon: <Bot size={14} /> },
  { value: 'storage', label: 'WebDAV', icon: <HardDrive size={14} /> },
  { value: 'security', label: '安全与外观', icon: <KeyRound size={14} /> },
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
    <Container size="md" py={{ base: 'md', sm: 'lg' }} px={{ base: 'sm', sm: 'md' }}>
      <Stack gap="md">
        <Title order={3}>系统设置</Title>

        <Tabs value={section} onChange={v => v && navigate(settingsPath(v as SettingsSection))}>
          <Box style={{ overflowX: 'auto' }} mb="md">
            <Tabs.List style={{ flexWrap: 'nowrap' }}>
              {SECTIONS.map(item => (
                <Tabs.Tab key={item.value} value={item.value} leftSection={item.icon}>
                  {item.label}
                </Tabs.Tab>
              ))}
            </Tabs.List>
          </Box>

          <Card padding="md">
            {section === 'security' && (
              <Stack gap="lg">
                <AppearanceSection />
                <Divider />
                <PasswordForm token={session.csrf_token} onChanged={onPasswordChanged} onDirty={setDirty} />
                <Divider />
                <SecurityEvents />
              </Stack>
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
                <Center py="xl"><Loader size="sm" /></Center>
              ) : (
                <Alert color="red" variant="light">
                  <Group justify="space-between">
                    <Text size="sm">{errorText(query.error)}</Text>
                    <Button size="compact-xs" variant="subtle" onClick={() => void query.refetch()}>重试</Button>
                  </Group>
                </Alert>
              )
            )}
            {section === 'storage' && query.data && (
              <WebDAVForm initial={query.data.webdav} token={session.csrf_token} onDirty={setDirty} />
            )}
            {section === 'model' && query.data && (
              <ModelForm initial={query.data.llm} token={session.csrf_token} onDirty={setDirty} />
            )}
          </Card>
        </Tabs>
      </Stack>
    </Container>
  )
}

function AppearanceSection() {
  const { colorScheme, setColorScheme } = useMantineColorScheme()
  return (
    <Stack gap="xs">
      <Text fw={600} size="sm">界面主题</Text>
      <SegmentedControl
        w="fit-content"
        value={colorScheme}
        onChange={v => setColorScheme(v as 'light' | 'dark' | 'auto')}
        data={[
          { value: 'light', label: '浅色' },
          { value: 'dark', label: '深色' },
          { value: 'auto', label: '跟随系统' },
        ]}
      />
    </Stack>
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
    <Stack gap="sm">
      <Text fw={600} size="sm">MCP 访问令牌</Text>
      <Group gap="xs" align="flex-end" wrap="nowrap">
        <TextInput label="Endpoint" readOnly value={endpoint} flex={1} styles={{ input: { fontFamily: 'var(--mantine-font-family-monospace)' } }} />
        <CopyButton value={endpoint}>
          {({ copied, copy }) => (
            <Button variant="default" leftSection={copied ? <Check size={14} /> : <Copy size={14} />} onClick={copy}>
              {copied ? '已复制' : '复制'}
            </Button>
          )}
        </CopyButton>
      </Group>

      {status.isPending && <Loader size="xs" />}
      {status.isError && <Alert color="red" variant="light">{errorText(status.error)}</Alert>}
      {status.isSuccess && (
        <Text size="xs" c="dimmed">{active ? '令牌已启用' : '尚未生成令牌'}</Text>
      )}

      {issued && (
        <Group gap="xs" align="flex-end" wrap="nowrap">
          <TextInput label="新令牌（仅显示一次）" readOnly value={issued} flex={1} styles={{ input: { fontFamily: 'var(--mantine-font-family-monospace)' } }} />
          <CopyButton value={issued}>
            {({ copied, copy }) => (
              <Button variant="light" leftSection={copied ? <Check size={14} /> : <Copy size={14} />} onClick={copy}>
                {copied ? '已复制' : '复制'}
              </Button>
            )}
          </CopyButton>
        </Group>
      )}

      {change.isError && <Alert color="red" variant="light">{errorText(change.error)}</Alert>}

      <Group gap="xs">
        <Button size="sm" loading={change.isPending && change.variables === 'issue'} disabled={!status.isSuccess} onClick={() => change.mutate('issue')}>
          {active ? '重新生成' : '生成令牌'}
        </Button>
        {active && (
          <Button size="sm" variant="light" color="red" loading={change.isPending && change.variables === 'revoke'} onClick={() => change.mutate('revoke')}>
            撤销
          </Button>
        )}
      </Group>
    </Stack>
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
    <form onSubmit={submit}>
      <Stack gap="sm" maw={420}>
        <Text fw={600} size="sm">修改密码</Text>
        <PasswordInput label="当前密码" autoComplete="current-password" maxLength={256} required disabled={pending} value={current} onChange={e => { setCurrent(e.currentTarget.value); onDirty(true) }} />
        <NewPasswordFields password={nextPw} confirm={confirmPw} disabled={pending}
          onPassword={value => { setNextPw(value); onDirty(true) }} onConfirm={value => { setConfirmPw(value); onDirty(true) }} />
        <Text size="xs" c="dimmed">修改后，所有浏览器会话和 MCP 令牌将失效。</Text>
        {error && <Alert color="red" variant="light">{error}</Alert>}
        <Group justify="flex-start">
          <Button type="submit" loading={pending}>修改密码</Button>
        </Group>
      </Stack>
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
    <form onSubmit={submit}>
      <Stack gap="sm" maw={520}>
        <Text fw={600} size="sm">WebDAV 存储</Text>
        <TextInput label="WebDAV 地址" type="url" value={url} disabled={pending} placeholder="https://nas.example.com/dav/" maxLength={2048} onChange={e => { setURL(e.currentTarget.value); onDirty(true) }} />
        <TextInput label="用户名" value={username} disabled={pending} autoComplete="off" maxLength={256} onChange={e => { setUsername(e.currentTarget.value); onDirty(true) }} />
        <TextInput label="密码" value={password} disabled={pending} autoComplete="off" maxLength={4096} onChange={e => { setPassword(e.currentTarget.value); onDirty(true) }} />
        {error && <Alert color="red" variant="light">{error}</Alert>}
        <Group justify="flex-start">
          <Button type="submit" loading={pending}>保存</Button>
        </Group>
      </Stack>
    </form>
  )
}

function ModelForm({ initial, token, onDirty }: { initial: SystemSettings['llm']; token: string; onDirty: (d: boolean) => void }) {
  const client = useQueryClient()
  const [url, setURL] = useState(initial.base_url)
  const [key, setKey] = useState(initial.api_key)
  const [model, setModel] = useState(initial.model)
  const [instructions, setInstructions] = useState(initial.instructions)
  const [compactThreshold, setCompactThreshold] = useState<number | string>(initial.compact_threshold)
  const [maxBrainSteps, setMaxBrainSteps] = useState<number | string>(initial.max_brain_steps ?? 188)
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
    <form onSubmit={submit}>
      <Stack gap="sm">
        <Text fw={600} size="sm">OpenAI Responses 接口</Text>
        <TextInput label="API Base URL" type="url" placeholder="https://api.openai.com/v1" disabled={pending !== null} maxLength={2048} value={url} onChange={e => { setURL(e.currentTarget.value); setModels(null); onDirty(true) }} />
        <TextInput label="API Key" autoComplete="off" disabled={pending !== null} maxLength={4096} value={key} onChange={e => { setKey(e.currentTarget.value); setModels(null); onDirty(true) }} />
        <Group align="flex-end" gap="xs" wrap="nowrap">
          <Select
            flex={1}
            label="模型"
            searchable
            placeholder={models ? '选择模型' : '先获取模型列表'}
            data={modelOptions}
            value={model || null}
            disabled={pending !== null}
            onChange={v => { setModel(v ?? ''); onDirty(true) }}
          />
          <Button variant="default" loading={pending === 'list'} disabled={!url.trim() || pending !== null} onClick={() => void fetchModels()}>
            获取模型
          </Button>
        </Group>

        <Stack gap={4}>
          <Group justify="space-between">
            <Text size="sm" fw={500}>系统提示词</Text>
            <Button size="compact-xs" variant="subtle" onClick={() => { setInstructions(initial.default_instructions); onDirty(true) }}>
              恢复默认
            </Button>
          </Group>
          <Textarea minRows={6} maxRows={14} autosize maxLength={16000} disabled={pending !== null} value={instructions} onChange={e => { setInstructions(e.currentTarget.value); onDirty(true) }} />
        </Stack>

        <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="sm">
          <NumberInput label="自动压缩阈值 (Tokens)" min={0} max={200000} disabled={pending !== null} value={compactThreshold} onChange={v => { setCompactThreshold(v); onDirty(true) }} />
          <NumberInput label="最大推理步数" min={1} max={999} disabled={pending !== null} value={maxBrainSteps} onChange={v => { setMaxBrainSteps(v); onDirty(true) }} />
        </SimpleGrid>

        {error && <Alert color="red" variant="light">{error}</Alert>}

        <Group justify="flex-start">
          <Button type="submit" loading={pending === 'save'} disabled={pending !== null}>保存</Button>
        </Group>
      </Stack>
    </form>
  )
}
