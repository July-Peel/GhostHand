import { useEffect, useId, useRef, useState } from 'react'
import type { FormEvent, InputHTMLAttributes, ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronDown, ChevronRight } from 'lucide-react'
import { errorText, post, request, requestError } from './api'
import {
  MfAlert,
  MfBadge,
  MfButton,
  MfField,
  MfInput,
  MfModal,
  MfPasswordInput,
  MfSelect,
  MfSpinner,
  MfTextarea,
} from './ui/Primitives'
import { notifications } from './ui/Toast'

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

type ConfirmDialogState = {
  title: string
  message: string
  confirmLabel: string
  onConfirm: () => void
}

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

function CheckboxItem({
  label,
  className = '',
  disabled,
  ...rest
}: Omit<InputHTMLAttributes<HTMLInputElement>, 'type'> & { label: ReactNode }) {
  return (
    <label
      className={`inline-flex items-center gap-1.5 text-[12.5px] select-none ${disabled ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'} ${className}`.trim()}
      style={{ color: 'var(--mf-ink)' }}
    >
      <input
        type="checkbox"
        disabled={disabled}
        style={{ accentColor: 'var(--mf-accent)' }}
        {...rest}
      />
      <span>{label}</span>
    </label>
  )
}

function DisclosureSection({
  title,
  subtle = false,
  children,
}: {
  title: ReactNode
  subtle?: boolean
  children: ReactNode
}) {
  const [open, setOpen] = useState(false)
  return (
    <div
      className="rounded-[10px] border overflow-hidden"
      style={{
        background: subtle ? 'var(--mf-card)' : 'var(--mf-card-subtle)',
        borderColor: 'var(--mf-border)',
      }}
    >
      <button
        type="button"
        aria-expanded={open}
        className="w-full flex items-center justify-between gap-2 px-3 py-2 text-xs font-medium text-left bg-transparent border-0 cursor-pointer"
        style={{ color: 'var(--mf-ink)' }}
        onClick={() => setOpen(v => !v)}
      >
        <span>{title}</span>
        {open ? <ChevronDown size={14} style={{ color: 'var(--mf-muted)' }} /> : <ChevronRight size={14} style={{ color: 'var(--mf-muted)' }} />}
      </button>
      <div
        hidden={!open}
        className={open ? 'px-3 py-2.5 border-t' : 'hidden'}
        style={{ borderColor: 'var(--mf-border)' }}
      >
        {children}
      </div>
    </div>
  )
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
  const [fileInputKey, setFileInputKey] = useState(0)
  const [verifyDevice, setVerifyDevice] = useState('')

  const [selectedSources, setSelectedSources] = useState<string[]>([])
  const [selectedDevices, setSelectedDevices] = useState<string[]>([])
  const [all, setAll] = useState(false)
  const [pushMode, setPushMode] = useState('replace')
  const [offline, setOffline] = useState(true)
  const [force, setForce] = useState(false)
  const [removeSync, setRemoveSync] = useState(false)
  const [confirmDialog, setConfirmDialog] = useState<ConfirmDialogState | null>(null)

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
        setFileInputKey(k => k + 1)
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
      setConfirmDialog({
        title: '移除节点音源',
        message: `确定从${all ? '所有节点' : '所选节点'}移除选中音源？`,
        confirmLabel: '确认移除',
        onConfirm: run,
      })
    } else {
      run()
    }
  }

  const clearNode = (node: Node) => {
    setConfirmDialog({
      title: `清空「${node.device_name}」音源`,
      message: '确定清空该节点上的全部音源？',
      confirmLabel: '确认清空',
      onConfirm: () => mutate.mutate({
        path: '/api/music/push',
        body: { mode: 'clear', all_devices: false, device_ids: [node.device_id], source_ids: [], sync_offline: true, force: false },
      }),
    })
  }

  const removeNodeSource = (node: Node, item: NodeSource) => {
    setConfirmDialog({
      title: `移除音源「${item.name}」`,
      message: `仅从节点「${node.device_name}」移除。`,
      confirmLabel: '确认移除',
      onConfirm: () => mutate.mutate({
        path: `/api/devices/${encodeURIComponent(node.device_id)}/music/sources/${encodeURIComponent(item.id)}/delete`,
        body: {},
      }),
    })
  }

  return (
    <div className="flex flex-col gap-5">
      <div className="flex flex-col gap-3">
        <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>导入音源</div>
        <form onSubmit={submitImport}>
          <div className="flex flex-col gap-2.5">
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
              <MfSelect
                label="导入方式"
                value={importMode}
                onChange={e => e.currentTarget.value && setImportMode(e.currentTarget.value)}
                options={[
                  { value: 'inline', label: '粘贴脚本' },
                  { value: 'file', label: '上传 .js' },
                  { value: 'url', label: 'URL 导入' },
                ]}
              />
              <MfInput
                label="显示名称"
                placeholder="默认脚本名"
                maxLength={150}
                value={importName}
                onChange={e => { setImportName(e.currentTarget.value); onDirty?.(true) }}
              />
              <MfInput
                label="优先级"
                type="number"
                min={-100000}
                max={100000}
                value={importPriority}
                onChange={e => { setImportPriority(e.currentTarget.value); onDirty?.(true) }}
              />
            </div>

            {importMode === 'inline' && (
              <MfTextarea
                label="源码"
                rows={4}
                required
                value={importScript}
                onChange={e => { setImportScript(e.currentTarget.value); onDirty?.(true) }}
              />
            )}
            {importMode === 'url' && (
              <MfInput
                label="音源 URL"
                type="url"
                required
                value={importURL}
                onChange={e => { setImportURL(e.currentTarget.value); onDirty?.(true) }}
              />
            )}
            {importMode === 'file' && (
              <MfField label="音源文件" required>
                <input
                  key={fileInputKey}
                  type="file"
                  accept=".js"
                  required
                  className="mf-field-input !py-1.5 text-xs"
                  onChange={e => {
                    setImportFile(e.currentTarget.files?.[0] ?? null)
                    onDirty?.(true)
                  }}
                />
              </MfField>
            )}

            <div className="max-w-[260px]">
              <MfSelect
                label="验证节点"
                value={verifyDevice}
                onChange={e => setVerifyDevice(e.currentTarget.value)}
                options={verifyOptions}
              />
            </div>

            <div className="flex items-center justify-start pt-0.5">
              <MfButton size="sm" variant="primary" type="submit" loading={mutate.isPending} disabled={verifierUnavailable}>
                导入并验证
              </MfButton>
            </div>
          </div>
        </form>
      </div>

      <hr className="border-0 border-t my-0" style={{ borderColor: 'var(--mf-border)' }} />

      <div className="flex flex-col gap-2.5">
        <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>音源库</div>
        {sources.isPending && <MfSpinner size={16} />}
        {sources.isError && <MfAlert tone="danger">{errorText(sources.error)}</MfAlert>}
        {sources.data?.length === 0 && (
          <div className="text-xs" style={{ color: 'var(--mf-muted)' }}>暂无音源</div>
        )}
        {sources.data?.map(source => (
          <div key={source.id} className="mf-card-subtle !p-3">
            <div className="flex items-center justify-between flex-wrap gap-2">
              <div className="flex items-center flex-wrap gap-2">
                <CheckboxItem
                  label={source.name}
                  checked={selectedSources.includes(source.id) && (source.enabled || removing)}
                  disabled={!source.enabled && !removing}
                  onChange={() => toggle(source.id, selectedSources, setSelectedSources)}
                />
                <MfBadge
                  size="sm"
                  tone={source.verify_status === 'verified' ? 'ok' : source.verify_status === 'failed' ? 'danger' : 'muted'}
                >
                  {labels[source.verify_status] ?? source.verify_status}
                </MfBadge>
                <span className="text-xs" style={{ color: 'var(--mf-muted)' }}>
                  {source.bound_devices} 台 · {source.verify_summary}
                </span>
              </div>
              <MfButton size="xs" variant="ghost" onClick={() => setDetailID(detailID === source.id ? '' : source.id)}>
                {detailID === source.id ? '收起' : '详情'}
              </MfButton>
            </div>
            {source.verify_error && source.verify_error !== source.verify_summary && (
              <div className="text-xs mt-1.5" style={{ color: 'var(--mf-danger-fg)' }}>
                {source.verify_error}
              </div>
            )}
          </div>
        ))}

        {detail.isError && <MfAlert tone="danger">{errorText(detail.error)}</MfAlert>}
        {detail.data && (
          <div className="mf-card !p-4">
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
              <div className="flex flex-col gap-2.5">
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                  <MfInput label="名称" name="name" defaultValue={detail.data.name} required />
                  <MfInput label="优先级" name="priority" type="number" defaultValue={String(detail.data.priority)} />
                </div>
                <CheckboxItem name="enabled" label="启用" defaultChecked={detail.data.enabled} />
                <MfTextarea label="源码" name="script" rows={5} defaultValue={detail.data.script_content} required />

                {alert && (
                  <MfAlert tone="info" className="py-2 text-xs">
                    <span>
                      {alert.log}{' '}
                      {updateURL && (
                        <a
                          href={updateURL}
                          target="_blank"
                          rel="noreferrer"
                          className="underline font-medium"
                          style={{ color: 'var(--mf-accent)' }}
                        >
                          更新
                        </a>
                      )}
                    </span>
                  </MfAlert>
                )}

                {verificationPlatforms.length > 0 && (
                  <div className="flex flex-col gap-1">
                    {verificationPlatforms.map(([platform, result]) => (
                      <div
                        key={platform}
                        className="text-xs"
                        style={{ color: result.ok || result.skipped ? 'var(--mf-muted)' : 'var(--mf-danger-fg)' }}
                      >
                        {platform} · {result.skipped ? `跳过 (${result.skip_reason ?? ''})` : [
                          result.ok ? result.format : probeFailure(result),
                          result.quality,
                          result.bitrate_kbps ? `${result.bitrate_kbps}k` : '',
                          result.elapsed_ms + 'ms',
                          !result.ok && result.error ? result.error : '',
                        ].filter(Boolean).join(' · ')}
                      </div>
                    ))}
                  </div>
                )}

                {verificationLogs.length > 0 && (
                  <DisclosureSection title={`脚本日志 (${verificationLogs.length})`}>
                    <pre
                      className="m-0 p-2.5 rounded-lg text-xs overflow-x-auto"
                      style={{
                        fontFamily: 'var(--mf-mono)',
                        background: 'var(--mf-card)',
                        border: '1px solid var(--mf-border)',
                        color: 'var(--mf-ink)',
                      }}
                    >
                      {verificationLogs.join('\n')}
                    </pre>
                  </DisclosureSection>
                )}

                <CheckboxItem
                  label="删除时同步卸载已绑定节点"
                  checked={removeSync}
                  onChange={e => setRemoveSync(e.currentTarget.checked)}
                />

                <div className="flex items-center gap-2 flex-wrap pt-1">
                  <MfButton size="sm" variant="primary" type="submit" loading={mutate.isPending}>保存</MfButton>
                  <MfButton
                    size="sm"
                    disabled={mutate.isPending || verifierUnavailable}
                    onClick={() => action('/verify', { check_lossless: true, device_id: verifyDevice })}
                  >
                    重新验证
                  </MfButton>
                  {detail.data.import_url && (
                    <MfButton
                      size="sm"
                      disabled={mutate.isPending || verifierUnavailable}
                      onClick={() => action('/update', { refetch_url: true, verify_device_id: verifyDevice })}
                    >
                      URL 更新
                    </MfButton>
                  )}
                  <MfButton
                    size="sm"
                    variant="danger"
                    disabled={mutate.isPending}
                    onClick={() => {
                      const targetName = detail.data?.name ?? ''
                      setConfirmDialog({
                        title: '删除音源',
                        message: `确定删除「${targetName}」？`,
                        confirmLabel: '删除',
                        onConfirm: () => mutate.mutate(
                          { path: '/api/music/sources/' + encodeURIComponent(detailID) + '/delete', body: { sync_affected_devices: removeSync } },
                          { onSuccess: () => { setDetailID(''); setSelectedSources(selectedSources.filter(id => id !== detailID)) } },
                        ),
                      })
                    }}
                  >
                    删除
                  </MfButton>
                </div>
              </div>
            </form>
          </div>
        )}
      </div>

      <hr className="border-0 border-t my-0" style={{ borderColor: 'var(--mf-border)' }} />

      <div className="flex flex-col gap-2.5">
        <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>节点推送</div>
        {nodes.isError && <MfAlert tone="danger">{errorText(nodes.error)}</MfAlert>}
        <form onSubmit={push}>
          <div className="flex flex-col gap-2.5">
            <CheckboxItem label="全部 Windows / Android 节点" checked={all} onChange={e => setAll(e.currentTarget.checked)} />
            {nodes.data?.map(node => {
              const nodeSources = mergeNodeSources(node)
              const loadedCount = node.loaded_sources?.length ?? 0
              const desiredCount = node.desired_sources?.length ?? loadedCount
              const isSyncing = node.sync_state === 'pushing' || node.sync_state === 'pending_offline'
              return (
                <div key={node.device_id} className="mf-card-subtle !p-3 flex flex-col gap-2">
                  <div className="flex items-center justify-between flex-wrap gap-2">
                    <div className="flex items-center flex-wrap gap-2">
                      <CheckboxItem
                        label={node.device_name}
                        checked={all || selectedDevices.includes(node.device_id)}
                        disabled={all}
                        onChange={() => toggle(node.device_id, selectedDevices, setSelectedDevices)}
                      />
                      <MfBadge size="sm" tone={node.conn_state === 'online' ? 'ok' : 'muted'}>
                        {node.conn_state === 'online' ? '在线' : '离线'}
                      </MfBadge>
                      <span className="text-xs" style={{ color: 'var(--mf-muted)' }}>
                        {labels[node.sync_state] ?? node.sync_state}
                      </span>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <MfButton
                        size="xs"
                        variant="ghost"
                        disabled={mutate.isPending}
                        onClick={() => mutate.mutate({
                          path: '/api/devices/' + encodeURIComponent(node.device_id) + '/music/resync',
                          body: {},
                        })}
                      >
                        重同步
                      </MfButton>
                      {nodeSources.length > 0 && (desiredCount > 0 || !isSyncing) && (
                        <MfButton
                          size="xs"
                          variant="danger"
                          disabled={mutate.isPending}
                          onClick={() => clearNode(node)}
                        >
                          清空
                        </MfButton>
                      )}
                    </div>
                  </div>

                  {nodeSources.length > 0 && (
                    <DisclosureSection subtle title={`已加载 ${loadedCount} / 目标 ${desiredCount}`}>
                      <div className="flex flex-col gap-1.5">
                        {nodeSources.map(item => (
                          <div key={item.id} className="flex items-center justify-between gap-2 text-xs">
                            <span style={{ color: 'var(--mf-ink)' }}>
                              {item.name}{item.loaded?.error ? ` · ${item.loaded.error}` : ''}
                            </span>
                            {(item.desired || !isSyncing) && (
                              <MfButton
                                size="xs"
                                variant="danger"
                                disabled={mutate.isPending}
                                onClick={() => removeNodeSource(node, item)}
                              >
                                移除
                              </MfButton>
                            )}
                          </div>
                        ))}
                      </div>
                    </DisclosureSection>
                  )}
                </div>
              )
            })}

            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <MfSelect
                label="推送方式"
                value={pushMode}
                onChange={e => e.currentTarget.value && setPushMode(e.currentTarget.value)}
                options={[
                  { value: 'replace', label: '替换' },
                  { value: 'merge', label: '追加或更新' },
                  { value: 'clear', label: '清空' },
                  { value: 'remove', label: '移除选中' },
                ]}
              />
            </div>

            <div className="flex flex-wrap items-center gap-4">
              <CheckboxItem label="离线节点上线后同步" checked={offline} onChange={e => setOffline(e.currentTarget.checked)} />
              {!removing && (
                <CheckboxItem label="允许推送未验证音源" checked={force} onChange={e => setForce(e.currentTarget.checked)} />
              )}
            </div>

            {mutate.isError && <MfAlert tone="danger">{errorText(mutate.error)}</MfAlert>}

            <div className="flex items-center justify-start pt-0.5">
              <MfButton
                size="sm"
                variant={removing ? 'danger-solid' : 'primary'}
                type="submit"
                loading={mutate.isPending}
                disabled={(!all && !selectedDevices.length) || (pushMode !== 'clear' && !sourceSelection.length)}
              >
                {removing ? '移除所选音源' : '推送到节点'}
              </MfButton>
            </div>
          </div>
        </form>
      </div>

      <hr className="border-0 border-t my-0" style={{ borderColor: 'var(--mf-border)' }} />

      <TTSSettings csrf={csrf} onDirty={onDirty} />

      <MfModal
        opened={Boolean(confirmDialog)}
        onClose={() => setConfirmDialog(null)}
        title={confirmDialog?.title}
        size="sm"
      >
        {confirmDialog && (
          <div className="flex flex-col gap-4">
            <div className="text-[13px]" style={{ color: 'var(--mf-ink)' }}>{confirmDialog.message}</div>
            <div className="flex items-center justify-end gap-2">
              <MfButton size="sm" onClick={() => setConfirmDialog(null)}>取消</MfButton>
              <MfButton
                size="sm"
                variant="danger-solid"
                onClick={() => {
                  const fn = confirmDialog.onConfirm
                  setConfirmDialog(null)
                  fn()
                }}
              >
                {confirmDialog.confirmLabel}
              </MfButton>
            </div>
          </div>
        )}
      </MfModal>
    </div>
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
    <div className="flex flex-col gap-3">
      <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>语音朗读 (TTS)</div>
      {config.isError && <MfAlert tone="danger">{errorText(config.error)}</MfAlert>}

      <div className="max-w-[260px]">
        <MfSelect
          label="应用范围"
          disabled={busy}
          value={scope}
          onChange={e => {
            save.reset(); preview.reset(); online.reset()
            onDirty?.(false)
            if (url.current) URL.revokeObjectURL(url.current)
            url.current = ''
            setAudioURL('')
            setScope(e.currentTarget.value)
          }}
          options={[
            { value: '', label: '全局默认' },
            ...(config.data?.devices.map(n => ({ value: n.device_id, label: n.device_name })) ?? []),
          ]}
        />
      </div>

      {device && (
        <div className="text-xs" style={{ color: 'var(--mf-muted)' }}>
          {device.inherit_global ? '跟随全局' : '独立配置'} · {device.synced ? '已同步' : (device.error || '待同步')}
        </div>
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

      <div className="max-w-[420px]">
        <MfInput
          label="试听文本"
          value={previewText}
          maxLength={300}
          onChange={e => setPreviewText(e.currentTarget.value)}
        />
      </div>
      {audioURL && <audio src={audioURL} controls autoPlay style={{ maxWidth: 420 }} />}
      {(save.isError || preview.isError || online.isError) && (
        <MfAlert tone="danger">{errorText(save.error ?? preview.error ?? online.error)}</MfAlert>
      )}
    </div>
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
  const voiceListId = useId()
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
      <div className="flex flex-col gap-2.5">
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <div>
            <MfInput
              label="音色"
              required
              list={voiceListId}
              value={voice}
              onChange={e => { setVoice(e.currentTarget.value); onDirty?.(true) }}
            />
            <datalist id={voiceListId}>
              {voices.map(v => <option key={v.id} value={v.id} />)}
            </datalist>
          </div>
          <MfInput label="语速" name="rate" defaultValue={selected.rate} required />
          <MfInput label="音调" name="pitch" defaultValue={selected.pitch} required />
          <MfInput label="音量 (%)" name="volume_pct" type="number" min={0} max={100} defaultValue={String(selected.volume_pct)} required />
        </div>

        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <MfSelect
            label="朗读时音乐"
            value={musicPolicy}
            onChange={e => { if (e.currentTarget.value) { setMusicPolicy(e.currentTarget.value); onDirty?.(true) } }}
            options={[
              { value: 'pause', label: '暂停音乐' },
              { value: 'duck', label: '压低至 15%' },
              { value: 'keep', label: '保持播放' },
            ]}
          />
          <MfSelect
            label="屏幕提示"
            value={marqueeMode}
            onChange={e => { if (e.currentTarget.value) { setMarqueeMode(e.currentTarget.value); onDirty?.(true) } }}
            options={[
              { value: 'flash_then_banner', label: '闪烁后保留提示' },
              { value: 'full', label: '持续边框' },
              { value: 'banner_only', label: '仅提示框' },
              { value: 'silent', label: '关闭提示' },
            ]}
          />
        </div>

        <DisclosureSection title="合成服务与协议参数">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <MfSelect
              label="合成方式"
              value={provider}
              onChange={e => { if (e.currentTarget.value) { setProvider(e.currentTarget.value); onDirty?.(true) } }}
              options={[
                { value: 'edge_tts', label: 'Edge-TTS' },
                { value: 'server_proxy', label: '服务端代理' },
                { value: 'openai_compatible', label: 'OpenAI 兼容' },
              ]}
            />
            <MfInput label="合成地址" name="edge_endpoint" defaultValue={selected.edge_endpoint} required />
            <MfPasswordInput label="客户端令牌" name="edge_client_token" defaultValue={selected.edge_client_token} autoComplete="off" />
            <MfInput label="Chromium 版本" name="edge_chromium_ver" defaultValue={selected.edge_chromium_ver} />
            <MfInput label="Sec-MS-GEC-Version" name="edge_sec_gec_ver" defaultValue={selected.edge_sec_gec_ver} />
            <MfInput label="HTTP 代理" name="proxy_url" type="url" defaultValue={selected.proxy_url} />
          </div>
        </DisclosureSection>

        {!device && <CheckboxItem name="push_online_devices" label="立即同步在线节点" defaultChecked />}

        <div className="flex items-center gap-2 flex-wrap pt-1">
          <MfButton size="sm" variant="primary" type="submit" loading={saving} disabled={busy}>保存音色</MfButton>
          {device && !device.inherit_global && (
            <MfButton size="sm" disabled={busy} onClick={() => onSave({ inherit_global: true })}>
              恢复全局
            </MfButton>
          )}
          <MfButton
            size="sm"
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
          </MfButton>
          <MfButton size="sm" variant="ghost" loading={refreshing} disabled={busy} onClick={onRefreshVoices}>
            刷新音色
          </MfButton>
        </div>
      </div>
    </form>
  )
}
