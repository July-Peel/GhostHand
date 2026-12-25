import { useEffect, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Accordion,
  Alert,
  Anchor,
  Autocomplete,
  Badge,
  Button,
  Checkbox,
  Code,
  Divider,
  FileInput,
  Group,
  Loader,
  NumberInput,
  Paper,
  PasswordInput,
  Select,
  SimpleGrid,
  Stack,
  Text,
  Textarea,
  TextInput,
} from '@mantine/core'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import { errorText, post, request, requestError } from './api'

type PlatformVerification = {
  ok: boolean; elapsed_ms: number; format?: string; quality?: string; error?: string; lossless_error?: string
  http_status?: number; size_bytes?: number; bitrate_kbps?: number
  catalog_ok?: boolean; catalog_error?: string
  skipped?: boolean; skip_reason?: string; rate_limited?: boolean; failure_kind?: string; probe_track?: string
}

type Source = {
  id: string; name: string; version: string; author: string; homepage: string; import_url: string
  priority: number; enabled: boolean; script_content?: string; verify_status: string; verify_summary: string; verify_error?: string
  verify_detail?: { update_alert?: { log: string; update_url?: string }; platforms?: Record<string, PlatformVerification>; console?: string[] }
  bound_devices: number
}

type DesiredSource = { id: string; name: string; version?: string; priority: number; sha256: string }
type LoadedSource = {
  id: string; name: string; state: string; error?: string
  sources?: Record<string, { actions: string[]; qualitys?: string[] | null }>
}

type Node = {
  device_id: string; device_name: string; platform: string; conn_state: string; sync_state: string
  verify_ready?: boolean
  desired_bundle_hash: string; applied_bundle_hash: string; detail: string
  loaded_sources: LoadedSource[] | null
  desired_sources?: DesiredSource[]
}

type NodeSource = { id: string; name: string; desired: boolean; loaded?: LoadedSource }
type Voice = { id: string; short_name: string; locale: string }
type Config = {
  provider: string; voice: string; rate: string; pitch: string; volume_pct: number; music_policy: string
  marquee_mode: string; edge_endpoint: string; edge_client_token: string; edge_chromium_ver: string
  edge_sec_gec_ver: string; proxy_url?: string; config_sha256: string
}
type VoiceSettings = { global: Config; devices: { device_id: string; device_name: string; config: Config; inherit_global: boolean; synced: boolean; error?: string }[] }

const ttsFields = ['provider', 'voice', 'rate', 'pitch', 'volume_pct', 'music_policy', 'marquee_mode',
  'edge_endpoint', 'edge_client_token', 'edge_chromium_ver', 'edge_sec_gec_ver', 'proxy_url'] as const

const keys = { sources: ['audio-sources'], devices: ['audio-devices'], config: ['tts-config'], voices: ['tts-voices'] } as const

const labels: Record<string, string> = {
  pending: '待验证', running: '验证中', verified: '可用', partial: '部分可用', deprecated: '需更新',
  failed: '失败', idle: '未配置', pushing: '同步中', pending_offline: '上线后同步', synced: '已生效', skipped_offline: '已跳过离线', loaded: '已加载',
}

function mergeNodeSources(node: Node): NodeSource[] {
  const loaded = node.loaded_sources ?? []
  if (!node.desired_sources) {
    return loaded.map(source => ({ id: source.id, name: source.name, desired: true, loaded: source }))
  }
  const merged = new Map<string, NodeSource>()
  for (const { id, name } of node.desired_sources) merged.set(id, { id, name, desired: true })
  for (const source of loaded) {
    const item = merged.get(source.id)
    if (item) item.loaded = source
    else merged.set(source.id, { id: source.id, name: source.name, desired: false, loaded: source })
  }
  return [...merged.values()]
}

function updateLink(value?: string) {
  try {
    const url = new URL(value ?? '')
    return ['https:', 'http:'].includes(url.protocol) && !url.username && !url.password ? url.href : undefined
  } catch {
    return undefined
  }
}

function probeFailure(result: PlatformVerification) {
  const error = result.error?.toLowerCase() ?? ''
  if (result.failure_kind === 'trial') return '仅试听'
  if (result.failure_kind === 'upstream' || (result.http_status ?? 0) >= 500 || /no such host|nxdomain/.test(error)) return '上游不可用'
  if (result.failure_kind === 'rate_limit' || result.http_status === 429 || /限流|rate limit|too many requests/.test(error)) return '限流'
  if (result.failure_kind === 'script') return '脚本异常'
  if (result.failure_kind === 'track') return '曲目不可用'
  if (result.failure_kind === 'timeout') return '超时'
  return '解析失败'
}

export function AudioSettings({ csrf, onDirty }: { csrf: string; onDirty?: (dirty: boolean) => void }) {
  const client = useQueryClient()
  const sources = useQuery({ queryKey: keys.sources, queryFn: () => request<Source[]>('/api/music/sources') })
  const nodes = useQuery({ queryKey: keys.devices, queryFn: () => request<Node[]>('/api/music/devices') })
  const [detailID, setDetailID] = useState('')
  const detail = useQuery({
    queryKey: [...keys.sources, detailID],
    queryFn: () => request<Source>('/api/music/sources/' + encodeURIComponent(detailID)),
    enabled: !!detailID,
  })
  const alert = detail.data?.verify_detail?.update_alert
  const updateURL = updateLink(alert?.update_url)
  const verificationPlatforms = Object.entries(detail.data?.verify_detail?.platforms ?? {})
  const verificationLogs = detail.data?.verify_detail?.console ?? []

  const [importMode, setImportMode] = useState('inline')
  const [importName, setImportName] = useState('')
  const [importPriority, setImportPriority] = useState<number | string>(100)
  const [importScript, setImportScript] = useState('')
  const [importURL, setImportURL] = useState('')
  const [importFile, setImportFile] = useState<File | null>(null)
  const [verifyDevice, setVerifyDevice] = useState('')

  const [selectedSources, setSelectedSources] = useState<string[]>([])
  const [selectedDevices, setSelectedDevices] = useState<string[]>([])
  const [all, setAll] = useState(false)
  const [pushMode, setPushMode] = useState('replace')
  const [offline, setOffline] = useState(true)
  const [force, setForce] = useState(false)
  const [removeSync, setRemoveSync] = useState(false)

  const onlineNodes = nodes.data?.filter(node => node.conn_state === 'online') ?? []
  const verifyNodes = onlineNodes.filter(node => node.verify_ready)
  const verifierUnavailable = verifyDevice !== '' && !verifyNodes.some(node => node.device_id === verifyDevice)
  const verifyOptions = [
    { value: '', label: '服务端验证' },
    ...verifyNodes.map(node => ({ value: node.device_id, label: `节点 · ${node.device_name}` })),
  ]

  const removing = pushMode === 'remove'
  const sourceSelection = selectedSources.filter(id => sources.data?.some(s => s.id === id && (s.enabled || removing)))
  const refresh = () => Promise.all([client.invalidateQueries({ queryKey: keys.sources }), client.invalidateQueries({ queryKey: keys.devices })])

  const mutate = useMutation({
    mutationFn: ({ path, body }: { path: string; body: object | FormData }) => request<{
      affected_devices?: string[]; sync_state?: string; results?: Node[]
    }>(
      path,
      body instanceof FormData ? { method: 'POST', headers: { 'X-CSRF-Token': csrf }, body } : post(body, csrf),
    ),
    onSuccess: async (result, { path, body }) => {
      const bound = path.endsWith('/update') ? result?.affected_devices : undefined
      let message = '已提交'
      if (bound?.length) {
        message = '已保存，需重推节点：' + bound.map(id => nodes.data?.find(n => n.device_id === id)?.device_name ?? id).join('、')
      } else if (/^\/api\/devices\/[^/]+\/music\/sources\/[^/]+\/delete$/.test(path)) {
        message = result.sync_state === 'pending_offline' ? '已标记上线后卸载' : '已下发卸载指令'
      } else if (path === '/api/music/push' && 'mode' in body && body.mode === 'remove') {
        if (result.results?.length === 0) message = '所选节点无此音源'
        else if (result.results?.every(n => n.sync_state === 'skipped_offline')) message = '已跳过离线节点'
      }
      notifications.show({ message, color: 'teal' })
      onDirty?.(false)
      await refresh()
    },
  })

  const toggle = (id: string, values: string[], set: (value: string[]) => void) =>
    set(values.includes(id) ? values.filter(v => v !== id) : [...values, id])

  const submitImport = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    let body: object | FormData
    if (importMode === 'file') {
      if (!importFile) return
      const data = new FormData()
      if (importName.trim()) data.set('name', importName.trim())
      data.set('priority', String(Number(importPriority) || 100))
      data.set('verify_device_id', verifyDevice)
      data.set('file', importFile)
      body = data
    } else {
      body = {
        mode: importMode,
        ...(importName.trim() ? { name: importName.trim() } : {}),
        priority: Number(importPriority) || 100,
        verify_device_id: verifyDevice,
        ...(importMode === 'url' ? { import_url: importURL } : { script: importScript }),
      }
    }
    mutate.mutate({ path: '/api/music/sources', body }, {
      onSuccess: () => {
        setImportName('')
        setImportScript('')
        setImportURL('')
        setImportFile(null)
      },
    })
  }

  const action = (suffix: string, body: object) => {
    mutate.mutate({ path: '/api/music/sources/' + encodeURIComponent(detailID) + suffix, body })
  }

  const push = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const run = () => mutate.mutate({
      path: '/api/music/push',
      body: {
        mode: pushMode,
        all_devices: all,
        device_ids: selectedDevices,
        source_ids: pushMode === 'clear' ? [] : sourceSelection,
        sync_offline: offline,
        force: !removing && force,
      },
    })
    if (removing) {
      modals.openConfirmModal({
        title: '移除节点音源',
        children: <Text size="sm">确定从{all ? '所有节点' : '所选节点'}移除选中音源？</Text>,
        labels: { confirm: '确认移除', cancel: '取消' },
        confirmProps: { color: 'red' },
        onConfirm: run,
      })
    } else {
      run()
    }
  }

  const clearNode = (node: Node) => {
    modals.openConfirmModal({
      title: `清空「${node.device_name}」音源`,
      children: <Text size="sm">确定清空该节点上的全部音源？</Text>,
      labels: { confirm: '确认清空', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => mutate.mutate({
        path: '/api/music/push',
        body: { mode: 'clear', all_devices: false, device_ids: [node.device_id], source_ids: [], sync_offline: true, force: false },
      }),
    })
  }

  const removeNodeSource = (node: Node, item: NodeSource) => {
    modals.openConfirmModal({
      title: `移除音源「${item.name}」`,
      children: <Text size="sm">仅从节点「{node.device_name}」移除。</Text>,
      labels: { confirm: '确认移除', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => mutate.mutate({
        path: `/api/devices/${encodeURIComponent(node.device_id)}/music/sources/${encodeURIComponent(item.id)}/delete`,
        body: {},
      }),
    })
  }

  return (
    <Stack gap="lg">
      <Stack gap="sm">
        <Text fw={600} size="sm">导入音源</Text>
        <form onSubmit={submitImport}>
          <Stack gap="xs">
            <SimpleGrid cols={{ base: 1, sm: 3 }} spacing="xs">
              <Select
                size="xs"
                label="导入方式"
                value={importMode}
                onChange={v => v && setImportMode(v)}
                data={[
                  { value: 'inline', label: '粘贴脚本' },
                  { value: 'file', label: '上传 .js' },
                  { value: 'url', label: 'URL 导入' },
                ]}
              />
              <TextInput size="xs" label="显示名称" placeholder="默认脚本名" maxLength={150} value={importName} onChange={e => { setImportName(e.currentTarget.value); onDirty?.(true) }} />
              <NumberInput size="xs" label="优先级" min={-100000} max={100000} value={importPriority} onChange={v => { setImportPriority(v); onDirty?.(true) }} />
            </SimpleGrid>

            {importMode === 'inline' && (
              <Textarea size="xs" label="源码" minRows={4} autosize required value={importScript} onChange={e => { setImportScript(e.currentTarget.value); onDirty?.(true) }} />
            )}
            {importMode === 'url' && (
              <TextInput size="xs" label="音源 URL" type="url" required value={importURL} onChange={e => { setImportURL(e.currentTarget.value); onDirty?.(true) }} />
            )}
            {importMode === 'file' && (
              <FileInput size="xs" label="音源文件" accept=".js" placeholder="选择 .js 文件" required value={importFile} onChange={f => { setImportFile(f); onDirty?.(true) }} />
            )}

            <Select size="xs" label="验证节点" value={verifyDevice} onChange={v => setVerifyDevice(v ?? '')} data={verifyOptions} maw={260} />

            <Group justify="flex-start">
              <Button size="xs" type="submit" loading={mutate.isPending} disabled={verifierUnavailable}>导入并验证</Button>
            </Group>
          </Stack>
        </form>
      </Stack>

      <Divider />

      <Stack gap="sm">
        <Text fw={600} size="sm">音源库</Text>
        {sources.isPending && <Loader size="xs" />}
        {sources.isError && <Alert color="red" variant="light">{errorText(sources.error)}</Alert>}
        {sources.data?.length === 0 && <Text size="xs" c="dimmed">暂无音源</Text>}
        {sources.data?.map(source => (
          <Paper key={source.id} withBorder p="xs" radius="sm">
            <Group justify="space-between" wrap="wrap" gap="xs">
              <Group gap="xs">
                <Checkbox
                  size="xs"
                  label={source.name}
                  checked={selectedSources.includes(source.id) && (source.enabled || removing)}
                  disabled={!source.enabled && !removing}
                  onChange={() => toggle(source.id, selectedSources, setSelectedSources)}
                />
                <Badge size="xs" color={source.verify_status === 'verified' ? 'teal' : source.verify_status === 'failed' ? 'red' : 'gray'}>
                  {labels[source.verify_status] ?? source.verify_status}
                </Badge>
                <Text size="xs" c="dimmed">{source.bound_devices} 台 · {source.verify_summary}</Text>
              </Group>
              <Button size="compact-xs" variant="subtle" onClick={() => setDetailID(detailID === source.id ? '' : source.id)}>
                {detailID === source.id ? '收起' : '详情'}
              </Button>
            </Group>
            {source.verify_error && source.verify_error !== source.verify_summary && (
              <Text size="xs" c="red" mt={4}>{source.verify_error}</Text>
            )}
          </Paper>
        ))}

        {detail.isError && <Alert color="red" variant="light">{errorText(detail.error)}</Alert>}
        {detail.data && (
          <Paper withBorder p="md" radius="md">
            <form
              key={detail.data.id + (detail.data.script_content ?? '')}
              onChange={() => onDirty?.(true)}
              onSubmit={event => {
                event.preventDefault()
                const values = new FormData(event.currentTarget)
                const script = String(values.get('script') ?? '')
                const original = (detail.data?.script_content ?? '').replace(/\r\n?/g, '\n')
                action('/update', {
                  name: values.get('name'),
                  priority: Number(values.get('priority')),
                  enabled: values.get('enabled') === 'on',
                  ...(script.replace(/\r\n?/g, '\n') === original ? {} : { script, verify_device_id: verifyDevice }),
                })
              }}
            >
              <Stack gap="xs">
                <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
                  <TextInput size="xs" label="名称" name="name" defaultValue={detail.data.name} required />
                  <TextInput size="xs" label="优先级" name="priority" type="number" defaultValue={String(detail.data.priority)} />
                </SimpleGrid>
                <Checkbox size="xs" name="enabled" label="启用" defaultChecked={detail.data.enabled} />
                <Textarea size="xs" label="源码" name="script" minRows={5} defaultValue={detail.data.script_content} required />

                {alert && (
                  <Alert color="blue" variant="light" py={6}>
                    <Text size="xs">
                      {alert.log} {updateURL && <Anchor href={updateURL} target="_blank" rel="noreferrer" size="xs">更新</Anchor>}
                    </Text>
                  </Alert>
                )}

                {verificationPlatforms.length > 0 && (
                  <Stack gap={4}>
                    {verificationPlatforms.map(([platform, result]) => (
                      <Text key={platform} size="xs" c={result.ok ? 'dimmed' : result.skipped ? 'dimmed' : 'red'}>
                        {platform} · {result.skipped ? `跳过 (${result.skip_reason ?? ''})` : [
                          result.ok ? result.format : probeFailure(result),
                          result.quality,
                          result.bitrate_kbps ? `${result.bitrate_kbps}k` : '',
                          result.elapsed_ms + 'ms',
                          !result.ok && result.error ? result.error : '',
                        ].filter(Boolean).join(' · ')}
                      </Text>
                    ))}
                  </Stack>
                )}

                {verificationLogs.length > 0 && (
                  <Accordion variant="separated" radius="sm">
                    <Accordion.Item value="logs">
                      <Accordion.Control><Text size="xs">脚本日志 ({verificationLogs.length})</Text></Accordion.Control>
                      <Accordion.Panel>
                        <Code block fz="xs">{verificationLogs.join('\n')}</Code>
                      </Accordion.Panel>
                    </Accordion.Item>
                  </Accordion>
                )}

                <Checkbox size="xs" label="删除时同步卸载已绑定节点" checked={removeSync} onChange={e => setRemoveSync(e.currentTarget.checked)} />

                <Group gap="xs" wrap="wrap">
                  <Button size="xs" type="submit" loading={mutate.isPending}>保存</Button>
                  <Button size="xs" variant="default" disabled={mutate.isPending || verifierUnavailable} onClick={() => action('/verify', { check_lossless: true, device_id: verifyDevice })}>
                    重新验证
                  </Button>
                  {detail.data.import_url && (
                    <Button size="xs" variant="default" disabled={mutate.isPending || verifierUnavailable} onClick={() => action('/update', { refetch_url: true, verify_device_id: verifyDevice })}>
                      URL 更新
                    </Button>
                  )}
                  <Button
                    size="xs"
                    variant="light"
                    color="red"
                    disabled={mutate.isPending}
                    onClick={() => {
                      modals.openConfirmModal({
                        title: '删除音源',
                        children: <Text size="sm">确定删除「{detail.data?.name}」？</Text>,
                        labels: { confirm: '删除', cancel: '取消' },
                        confirmProps: { color: 'red' },
                        onConfirm: () => mutate.mutate(
                          { path: '/api/music/sources/' + encodeURIComponent(detailID) + '/delete', body: { sync_affected_devices: removeSync } },
                          { onSuccess: () => { setDetailID(''); setSelectedSources(selectedSources.filter(id => id !== detailID)) } },
                        ),
                      })
                    }}
                  >
                    删除
                  </Button>
                </Group>
              </Stack>
            </form>
          </Paper>
        )}
      </Stack>

      <Divider />

      <Stack gap="sm">
        <Text fw={600} size="sm">节点推送</Text>
        {nodes.isError && <Alert color="red" variant="light">{errorText(nodes.error)}</Alert>}
        <form onSubmit={push}>
          <Stack gap="xs">
            <Checkbox size="xs" label="全部 Windows / Android 节点" checked={all} onChange={e => setAll(e.currentTarget.checked)} />
            {nodes.data?.map(node => {
              const nodeSources = mergeNodeSources(node)
              const loadedCount = node.loaded_sources?.length ?? 0
              const desiredCount = node.desired_sources?.length ?? loadedCount
              const isSyncing = node.sync_state === 'pushing' || node.sync_state === 'pending_offline'
              return (
                <Paper key={node.device_id} withBorder p="xs" radius="sm">
                  <Stack gap={6}>
                    <Group justify="space-between" wrap="wrap" gap="xs">
                      <Group gap="xs">
                        <Checkbox
                          size="xs"
                          label={node.device_name}
                          checked={all || selectedDevices.includes(node.device_id)}
                          disabled={all}
                          onChange={() => toggle(node.device_id, selectedDevices, setSelectedDevices)}
                        />
                        <Badge size="xs" color={node.conn_state === 'online' ? 'teal' : 'gray'}>
                          {node.conn_state === 'online' ? '在线' : '离线'}
                        </Badge>
                        <Text size="xs" c="dimmed">{labels[node.sync_state] ?? node.sync_state}</Text>
                      </Group>
                      <Group gap="xs">
                        <Button size="compact-xs" variant="subtle" disabled={mutate.isPending} onClick={() => mutate.mutate({
                          path: '/api/devices/' + encodeURIComponent(node.device_id) + '/music/resync',
                          body: {},
                        })}>
                          重同步
                        </Button>
                        {nodeSources.length > 0 && (desiredCount > 0 || !isSyncing) && (
                          <Button size="compact-xs" variant="subtle" color="red" disabled={mutate.isPending} onClick={() => clearNode(node)}>
                            清空
                          </Button>
                        )}
                      </Group>
                    </Group>

                    {nodeSources.length > 0 && (
                      <Accordion variant="filled" radius="sm">
                        <Accordion.Item value="ns">
                          <Accordion.Control py={4}>
                            <Text size="xs">已加载 {loadedCount} / 目标 {desiredCount}</Text>
                          </Accordion.Control>
                          <Accordion.Panel>
                            <Stack gap={4}>
                              {nodeSources.map(item => (
                                <Group key={item.id} justify="space-between" gap="xs">
                                  <Text size="xs">{item.name}{item.loaded?.error ? ` · ${item.loaded.error}` : ''}</Text>
                                  {(item.desired || !isSyncing) && (
                                    <Button size="compact-xs" variant="subtle" color="red" disabled={mutate.isPending} onClick={() => removeNodeSource(node, item)}>
                                      移除
                                    </Button>
                                  )}
                                </Group>
                              ))}
                            </Stack>
                          </Accordion.Panel>
                        </Accordion.Item>
                      </Accordion>
                    )}
                  </Stack>
                </Paper>
              )
            })}

            <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
              <Select
                size="xs"
                label="推送方式"
                value={pushMode}
                onChange={v => v && setPushMode(v)}
                data={[
                  { value: 'replace', label: '替换' },
                  { value: 'merge', label: '追加或更新' },
                  { value: 'clear', label: '清空' },
                  { value: 'remove', label: '移除选中' },
                ]}
              />
            </SimpleGrid>

            <Group gap="md">
              <Checkbox size="xs" label="离线节点上线后同步" checked={offline} onChange={e => setOffline(e.currentTarget.checked)} />
              {!removing && <Checkbox size="xs" label="允许推送未验证音源" checked={force} onChange={e => setForce(e.currentTarget.checked)} />}
            </Group>

            {mutate.isError && <Alert color="red" variant="light">{errorText(mutate.error)}</Alert>}

            <Group justify="flex-start">
              <Button
                size="xs"
                type="submit"
                loading={mutate.isPending}
                disabled={(!all && !selectedDevices.length) || (pushMode !== 'clear' && !sourceSelection.length)}
              >
                {removing ? '移除所选音源' : '推送到节点'}
              </Button>
            </Group>
          </Stack>
        </form>
      </Stack>

      <Divider />

      <TTSSettings csrf={csrf} onDirty={onDirty} />
    </Stack>
  )
}

function TTSSettings({ csrf, onDirty }: { csrf: string; onDirty?: (dirty: boolean) => void }) {
  const client = useQueryClient()
  const config = useQuery({ queryKey: keys.config, queryFn: () => request<VoiceSettings>('/api/tts/config') })
  const voices = useQuery({ queryKey: keys.voices, queryFn: () => request<Voice[]>('/api/tts/voices?locale=zh') })
  const [scope, setScope] = useState('')
  const [audioURL, setAudioURL] = useState('')
  const [previewText, setPreviewText] = useState('君不见，黄河之水天上来。')
  const url = useRef('')
  useEffect(() => () => { if (url.current) URL.revokeObjectURL(url.current) }, [])

  const device = config.data?.devices.find(node => node.device_id === scope)
  const selected = device?.config ?? config.data?.global

  const save = useMutation({
    mutationFn: (body: object) => request<Config>(
      scope ? '/api/devices/' + encodeURIComponent(scope) + '/tts/config' : '/api/tts/config',
      post(body, csrf),
    ),
    onSuccess: async () => {
      notifications.show({ message: '语音配置已保存', color: 'teal' })
      onDirty?.(false)
      await client.invalidateQueries({ queryKey: keys.config })
    },
  })

  const preview = useMutation({
    mutationFn: async (body: object) => {
      const path = '/api/tts/preview'
      const result = await fetch(path, post(body, csrf))
      if (!result.ok) throw requestError(path, result.status, await result.json().catch(() => null))
      return result.blob()
    },
    onSuccess: audio => {
      if (url.current) URL.revokeObjectURL(url.current)
      url.current = URL.createObjectURL(audio)
      setAudioURL(url.current)
    },
  })

  const online = useMutation({
    mutationFn: () => request<Voice[]>('/api/tts/voices?refresh=1&locale=zh'),
    onSuccess: result => {
      client.setQueryData(keys.voices, result)
      notifications.show({ message: `已刷新 ${result.length} 个音色`, color: 'teal' })
    },
  })

  const busy = save.isPending || preview.isPending || online.isPending

  return (
    <Stack gap="sm">
      <Text fw={600} size="sm">语音朗读 (TTS)</Text>
      {config.isError && <Alert color="red" variant="light">{errorText(config.error)}</Alert>}

      <Select
        size="xs"
        label="应用范围"
        maw={260}
        disabled={busy}
        value={scope}
        onChange={v => {
          save.reset(); preview.reset(); online.reset()
          onDirty?.(false)
          if (url.current) URL.revokeObjectURL(url.current)
          url.current = ''
          setAudioURL('')
          setScope(v ?? '')
        }}
        data={[
          { value: '', label: '全局默认' },
          ...(config.data?.devices.map(n => ({ value: n.device_id, label: n.device_name })) ?? []),
        ]}
      />

      {device && (
        <Text size="xs" c="dimmed">
          {device.inherit_global ? '跟随全局' : '独立配置'} · {device.synced ? '已同步' : (device.error || '待同步')}
        </Text>
      )}

      {selected && (
        <TTSConfigForm
          key={scope + selected.config_sha256}
          selected={selected}
          device={device}
          scope={scope}
          voices={voices.data ?? []}
          previewText={previewText}
          busy={busy}
          saving={save.isPending}
          previewing={preview.isPending}
          refreshing={online.isPending}
          onDirty={onDirty}
          onSave={body => save.mutate(body)}
          onPreview={body => preview.mutate(body)}
          onRefreshVoices={() => online.mutate()}
        />
      )}

      <TextInput size="xs" label="试听文本" maw={420} value={previewText} maxLength={300} onChange={e => setPreviewText(e.currentTarget.value)} />
      {audioURL && <audio src={audioURL} controls autoPlay style={{ maxWidth: 420 }} />}
      {(save.isError || preview.isError || online.isError) && (
        <Alert color="red" variant="light">{errorText(save.error ?? preview.error ?? online.error)}</Alert>
      )}
    </Stack>
  )
}

function TTSConfigForm({
  selected,
  device,
  scope,
  voices,
  previewText,
  busy,
  saving,
  previewing,
  refreshing,
  onDirty,
  onSave,
  onPreview,
  onRefreshVoices,
}: {
  selected: Config
  device: VoiceSettings['devices'][number] | undefined
  scope: string
  voices: Voice[]
  previewText: string
  busy: boolean
  saving: boolean
  previewing: boolean
  refreshing: boolean
  onDirty?: (dirty: boolean) => void
  onSave: (body: object) => void
  onPreview: (body: object) => void
  onRefreshVoices: () => void
}) {
  const [voice, setVoice] = useState(selected.voice)
  const [musicPolicy, setMusicPolicy] = useState(selected.music_policy)
  const [marqueeMode, setMarqueeMode] = useState(selected.marquee_mode)
  const [provider, setProvider] = useState(selected.provider)

  function readData(form: HTMLFormElement): Record<string, FormDataEntryValue | number | boolean> {
    const body = Object.fromEntries(new FormData(form).entries())
    return {
      ...body,
      voice,
      music_policy: musicPolicy,
      marquee_mode: marqueeMode,
      provider,
      volume_pct: Number(body.volume_pct),
      push_online_devices: body.push_online_devices === 'on',
    }
  }

  return (
    <form
      onChange={() => onDirty?.(true)}
      onSubmit={event => {
        event.preventDefault()
        const data = readData(event.currentTarget)
        if (device) {
          const changes = Object.fromEntries(ttsFields.filter(key => data[key] !== (selected[key] ?? '')).map(key => [key, data[key]]))
          if (Object.keys(changes).length === 0) return
          onSave(changes)
        } else {
          onSave(data)
        }
      }}
    >
      <Stack gap="xs">
        <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
          <Autocomplete
            size="xs"
            label="音色"
            required
            value={voice}
            onChange={v => { setVoice(v); onDirty?.(true) }}
            data={voices.map(v => v.id)}
          />
          <TextInput size="xs" label="语速" name="rate" defaultValue={selected.rate} required />
          <TextInput size="xs" label="音调" name="pitch" defaultValue={selected.pitch} required />
          <TextInput size="xs" label="音量 (%)" name="volume_pct" type="number" min={0} max={100} defaultValue={String(selected.volume_pct)} required />
        </SimpleGrid>

        <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
          <Select
            size="xs"
            label="朗读时音乐"
            value={musicPolicy}
            onChange={v => { if (v) { setMusicPolicy(v); onDirty?.(true) } }}
            data={[
              { value: 'pause', label: '暂停音乐' },
              { value: 'duck', label: '压低至 15%' },
              { value: 'keep', label: '保持播放' },
            ]}
          />
          <Select
            size="xs"
            label="屏幕提示"
            value={marqueeMode}
            onChange={v => { if (v) { setMarqueeMode(v); onDirty?.(true) } }}
            data={[
              { value: 'flash_then_banner', label: '闪烁后保留提示' },
              { value: 'full', label: '持续边框' },
              { value: 'banner_only', label: '仅提示框' },
              { value: 'silent', label: '关闭提示' },
            ]}
          />
        </SimpleGrid>

        <Accordion variant="separated" radius="sm">
          <Accordion.Item value="proto">
            <Accordion.Control><Text size="xs">合成服务与协议参数</Text></Accordion.Control>
            <Accordion.Panel>
              <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
                <Select
                  size="xs"
                  label="合成方式"
                  value={provider}
                  onChange={v => { if (v) { setProvider(v); onDirty?.(true) } }}
                  data={[
                    { value: 'edge_tts', label: 'Edge-TTS' },
                    { value: 'server_proxy', label: '服务端代理' },
                    { value: 'openai_compatible', label: 'OpenAI 兼容' },
                  ]}
                />
                <TextInput size="xs" label="合成地址" name="edge_endpoint" defaultValue={selected.edge_endpoint} required />
                <PasswordInput size="xs" label="客户端令牌" name="edge_client_token" defaultValue={selected.edge_client_token} autoComplete="off" />
                <TextInput size="xs" label="Chromium 版本" name="edge_chromium_ver" defaultValue={selected.edge_chromium_ver} />
                <TextInput size="xs" label="Sec-MS-GEC-Version" name="edge_sec_gec_ver" defaultValue={selected.edge_sec_gec_ver} />
                <TextInput size="xs" label="HTTP 代理" name="proxy_url" type="url" defaultValue={selected.proxy_url} />
              </SimpleGrid>
            </Accordion.Panel>
          </Accordion.Item>
        </Accordion>

        {!device && <Checkbox size="xs" name="push_online_devices" label="立即同步在线节点" defaultChecked />}

        <Group gap="xs" wrap="wrap">
          <Button size="xs" type="submit" loading={saving} disabled={busy}>保存音色</Button>
          {device && !device.inherit_global && (
            <Button size="xs" variant="default" disabled={busy} onClick={() => onSave({ inherit_global: true })}>
              恢复全局
            </Button>
          )}
          <Button
            size="xs"
            variant="default"
            loading={previewing}
            disabled={busy}
            onClick={event => {
              const form = event.currentTarget.form
              if (!form) return
              const data = readData(form)
              const fields = ['voice', 'rate', 'pitch', 'provider', 'edge_endpoint', 'edge_client_token', 'edge_chromium_ver', 'edge_sec_gec_ver', 'proxy_url']
              const overrides = Object.fromEntries(fields.map(field => [field, data[field]]))
              onPreview({ ...overrides, device_id: scope, text: previewText })
            }}
          >
            试听
          </Button>
          <Button size="xs" variant="subtle" loading={refreshing} disabled={busy} onClick={onRefreshVoices}>
            刷新音色
          </Button>
        </Group>
      </Stack>
    </form>
  )
}
