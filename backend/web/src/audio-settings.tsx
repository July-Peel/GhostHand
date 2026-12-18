import { useEffect, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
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
type DesiredSource = {
  id: string; name: string; version?: string; priority: number; sha256: string
}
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
  failed: '失败', idle: '未配置', pushing: '正在同步', pending_offline: '上线后同步', synced: '已生效', skipped_offline: '跳过离线设备', loaded: '已加载',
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
  if (result.failure_kind === 'trial') return '仅返回试听'
  if (result.failure_kind === 'upstream' || (result.http_status ?? 0) >= 500 || /no such host|nxdomain/.test(error)) return '上游接口离线或不可用'
  if (result.failure_kind === 'rate_limit' || result.http_status === 429 || /限流|rate limit|too many requests|过速|过快|频繁/.test(error)) return '触发限流'
  if (result.failure_kind === 'script') return '脚本异常'
  if (result.failure_kind === 'track') return '曲目不可用'
  if (result.failure_kind === 'timeout') return '探活超时'
  return '解析失败'
}

export function AudioSettings({ csrf, onDirty }: { csrf: string; onDirty?: (dirty: boolean) => void }) {
  const client = useQueryClient()
  const sources = useQuery({ queryKey: keys.sources, queryFn: () => request<Source[]>('/api/music/sources') })
  const nodes = useQuery({ queryKey: keys.devices, queryFn: () => request<Node[]>('/api/music/devices') })
  const [detailID, setDetailID] = useState('')
  const detail = useQuery({
    queryKey: [...keys.sources, detailID], queryFn: () => request<Source>('/api/music/sources/' + encodeURIComponent(detailID)),
    enabled: !!detailID,
  })
  const alert = detail.data?.verify_detail?.update_alert
  const updateURL = updateLink(alert?.update_url)
  const verificationPlatforms = Object.entries(detail.data?.verify_detail?.platforms ?? {})
  const verificationLogs = detail.data?.verify_detail?.console ?? []
  const [importMode, setImportMode] = useState('inline')
  const [importFormKey, setImportFormKey] = useState(0)
  const [verifyDevice, setVerifyDevice] = useState('')
  const [selectedSources, setSelectedSources] = useState<string[]>([])
  const [selectedDevices, setSelectedDevices] = useState<string[]>([])
  const [all, setAll] = useState(false)
  const [pushMode, setPushMode] = useState('replace')
  const [offline, setOffline] = useState(true)
  const [force, setForce] = useState(false)
  const [removeSync, setRemoveSync] = useState(false)
  const [notice, setNotice] = useState('')
  const onlineNodes = nodes.data?.filter(node => node.conn_state === 'online') ?? []
  const verifyNodes = onlineNodes.filter(node => node.verify_ready)
  const verifierUnavailable = verifyDevice !== '' && !verifyNodes.some(node => node.device_id === verifyDevice)
  const verificationPicker = (hintID: string) => <div>
    <label>验证方式<select value={verifyDevice} aria-describedby={hintID} onChange={event => setVerifyDevice(event.target.value)}>
      <option value="">服务端验证</option>
      {verifyNodes.map(node => <option key={node.device_id} value={node.device_id}>节点验证 · {node.device_name}</option>)}
      {verifierUnavailable && <option value={verifyDevice} disabled>所选验证节点暂不可用</option>}
    </select></label>
    <div id={hintID}>
      <p className="settings-hint">若服务端部署在海外或受限网络，建议选择国内在线节点验证。</p>
      {onlineNodes.length > 0 && verifyNodes.length === 0 && <p className="settings-hint">
        当前在线节点尚未支持音源验证，请升级 Windows/Android 节点至新版 Core 后即可选择节点验证。
      </p>}
    </div>
  </div>
  const removing = pushMode === 'remove'
  const sourceSelection = selectedSources.filter(id => sources.data?.some(s => s.id === id && (s.enabled || removing)))
  const refresh = () => Promise.all([client.invalidateQueries({ queryKey: keys.sources }), client.invalidateQueries({ queryKey: keys.devices })])
  const mutate = useMutation({
    mutationFn: ({ path, body }: { path: string; body: object | FormData }) => request<{
      affected_devices?: string[]; sync_state?: string; results?: Node[]
    }>(path,
      body instanceof FormData ? { method: 'POST', headers: { 'X-CSRF-Token': csrf }, body } : post(body, csrf)),
    onSuccess: async (result, { path, body }) => {
      const bound = path.endsWith('/update') ? result?.affected_devices : undefined
      let message = '已提交'
      if (bound?.length) {
        message = '已保存。下列节点需重新推送才能应用变更：' + bound.map(id => nodes.data?.find(node => node.device_id === id)?.device_name ?? id).join('、')
      } else if (/^\/api\/devices\/[^/]+\/music\/sources\/[^/]+\/delete$/.test(path)) {
        message = result.sync_state === 'pending_offline'
          ? '已从节点期望列表移除，节点上线后将自动卸载。'
          : '已向节点下发移除指令，正在热卸载…'
      } else if (path === '/api/music/push' && 'mode' in body && body.mode === 'remove') {
        if (result.results?.length === 0) message = '所选节点没有这些音源。'
        else if (result.results?.every(node => node.sync_state === 'skipped_offline')) message = '已跳过所选离线节点。'
      }
      setNotice(message)
      onDirty?.(false)
      await refresh()
    },
  })
  useEffect(() => {
    const events = new EventSource('/api/events')
    for (const [event, key] of [
      ['music.source.verified', keys.sources], ['device.changed', keys.devices], ['tts.device.sync', keys.config],
    ] as const) {
      events.addEventListener(event, () => { void client.invalidateQueries({ queryKey: key }) })
    }
    events.addEventListener('music.device.sync', () => {
      void client.invalidateQueries({ queryKey: keys.devices })
      void client.invalidateQueries({ queryKey: keys.sources })
    })
    events.addEventListener('refresh', () => {
      for (const key of [keys.sources, keys.devices, keys.config]) void client.invalidateQueries({ queryKey: key })
    })
    return () => events.close()
  }, [client])
  const toggle = (id: string, values: string[], set: (value: string[]) => void) =>
    set(values.includes(id) ? values.filter(value => value !== id) : [...values, id])
  const submitImport = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const data = new FormData(event.currentTarget)
    const name = String(data.get('name') ?? '').trim()
    if (importMode === 'file') data.set('verify_device_id', verifyDevice)
    const body = importMode === 'file' ? data : {
      mode: importMode, ...(name ? { name } : {}), priority: Number(data.get('priority')), verify_device_id: verifyDevice,
      ...(importMode === 'url' ? { import_url: data.get('import_url') } : { script: data.get('script') }),
    }
    mutate.mutate({ path: '/api/music/sources', body }, { onSuccess: () => setImportFormKey(key => key + 1) })
  }
  const action = (suffix: string, body: object) => {
    mutate.mutate({ path: '/api/music/sources/' + encodeURIComponent(detailID) + suffix, body })
  }
  const push = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (removing && !window.confirm(`确定从${all ? '所有 Windows 和 Android 节点' : '所选节点'}移除选中的音源吗？音源仍保留在中央音源库。`)) return
    mutate.mutate({ path: '/api/music/push', body: {
      mode: pushMode, all_devices: all, device_ids: selectedDevices,
      source_ids: pushMode === 'clear' ? [] : sourceSelection, sync_offline: offline, force: !removing && force,
    } })
  }
  const clearNode = (node: Node) => {
    if (!window.confirm(`确定清空节点「${node.device_name}」上的全部音源吗？此操作仅影响该节点。`)) return
    mutate.mutate({ path: '/api/music/push', body: {
      mode: 'clear', all_devices: false, device_ids: [node.device_id], source_ids: [], sync_offline: true, force: false,
    } })
  }
  const removeNodeSource = (node: Node, item: NodeSource) => {
    if (!window.confirm(`确定从节点「${node.device_name}」移除音源「${item.name}」吗？此操作仅影响该节点。`)) return
    mutate.mutate({
      path: `/api/devices/${encodeURIComponent(node.device_id)}/music/sources/${encodeURIComponent(item.id)}/delete`, body: {},
    })
  }

  return <section className="settings-form audio-settings" aria-label="音频设置">
    <h3>导入音乐音源</h3>
    <form className="settings-form" key={importFormKey} onSubmit={submitImport} onChange={() => onDirty?.(true)}>
      <label>导入方式<select value={importMode} onChange={event => setImportMode(event.target.value)}>
        <option value="inline">粘贴脚本</option><option value="file">上传 .js</option><option value="url">从 URL 导入</option>
      </select></label>
      <label>显示名称<input name="name" maxLength={150} placeholder="使用脚本名称" /></label>
      <label>优先级<input name="priority" type="number" defaultValue={100} min={-100000} max={100000} /></label>
      {importMode === 'inline' && <label>源码<textarea name="script" rows={5} required /></label>}
      {importMode === 'url' && <label>音源 URL<input name="import_url" type="url" required /></label>}
      {importMode === 'file' && <label>音源文件<input name="file" type="file" accept=".js" required /></label>}
      {verificationPicker('music-import-verification-hint')}
      <button className="primary-button" disabled={mutate.isPending || verifierUnavailable}>导入并验证</button>
    </form>

    <h3>音源库</h3>
    {sources.isPending && <p role="status">正在读取音源…</p>}
    {sources.isError && <p role="alert" className="inline-error">{errorText(sources.error)}</p>}
    {sources.data?.length === 0 && <p className="settings-hint">暂无音源。</p>}
    {sources.data?.map(source => <div className="audio-list-row" key={source.id}>
      <label><input type="checkbox" checked={selectedSources.includes(source.id) && (source.enabled || removing)} disabled={!source.enabled && !removing}
        onChange={() => toggle(source.id, selectedSources, setSelectedSources)} /> {source.name}</label>
      <span>{labels[source.verify_status] ?? source.verify_status} · 已推送 {source.bound_devices} 台 · {source.verify_summary}</span>
      {source.verify_error && source.verify_error !== source.verify_summary && <small className="audio-verify-error">原因：{source.verify_error}</small>}
      <button type="button" className="text-button" onClick={() => setDetailID(detailID === source.id ? '' : source.id)}>详情</button>
    </div>)}
    {detail.isError && <p className="inline-error" role="alert">{errorText(detail.error)}</p>}
    {detail.data && <form className="settings-form" key={detail.data.id + (detail.data.script_content ?? '')} onChange={() => onDirty?.(true)} onSubmit={event => {
      event.preventDefault()
      const values = new FormData(event.currentTarget)
      const script = String(values.get('script') ?? '')
      const original = (detail.data?.script_content ?? '').replace(/\r\n?/g, '\n')
      action('/update', { name: values.get('name'), priority: Number(values.get('priority')),
        enabled: values.get('enabled') === 'on', ...(script.replace(/\r\n?/g, '\n') === original ? {} : { script, verify_device_id: verifyDevice }) })
    }}>
      <label>名称<input name="name" defaultValue={detail.data.name} required /></label>
      <label>优先级<input name="priority" type="number" defaultValue={detail.data.priority} min={-100000} max={100000} /></label>
      <label><input name="enabled" type="checkbox" defaultChecked={detail.data.enabled} /> 启用</label>
      <label>源码<textarea name="script" rows={5} defaultValue={detail.data.script_content} required /></label>
      {alert && <p className="settings-hint">{alert.log} {updateURL && <a href={updateURL} target="_blank" rel="noreferrer">查看音源更新</a>}</p>}
      {verificationPlatforms.map(([platform, result]) => result.skipped
        ? <p className="settings-hint" key={platform}>{platform} · 已跳过 · {result.skip_reason ?? '暂未内置该平台目录'}</p>
        : <div key={platform}>
          <p className="settings-hint">
            {platform} · {[
              result.ok ? result.format : probeFailure(result),
              result.quality,
              result.bitrate_kbps ? '约 ' + result.bitrate_kbps + ' kbps' : '',
              result.size_bytes && result.size_bytes > 0 ? (result.size_bytes / 1048576).toFixed(2) + ' MiB' : '',
              result.http_status ? 'HTTP ' + result.http_status : '',
              result.elapsed_ms + ' ms',
            ].filter(Boolean).join(' · ')}
          </p>
          {result.probe_track && <p className="settings-hint">探活曲目 {result.probe_track}</p>}
          {result.rate_limited && result.failure_kind !== 'rate_limit' && <p className="settings-hint">探活期间触发限流，已降低请求频率。</p>}
          {!result.ok && result.error && <p className="audio-verify-error">{result.error}</p>}
          {result.lossless_error && <p className="audio-verify-error">无损验证失败 · {result.lossless_error}</p>}
          {result.catalog_ok === false && <p className="audio-verify-error">
            ⚠ 目录搜索不可用{result.catalog_error && ' · ' + result.catalog_error}
          </p>}
        </div>)}
      {verificationPlatforms.some(([, result]) => !result.ok && !result.skipped) &&
        <p className="settings-hint">平台解析失败可能与音源脚本或其上游服务有关。可搭配其他音源作为备用。</p>}
      {verificationLogs.length > 0 && <details><summary>脚本日志（{verificationLogs.length} 条）</summary><pre>{verificationLogs.join('\n')}</pre></details>}
      {verificationPicker('music-detail-verification-hint')}
      <div className="audio-button-row">
        <button className="primary-button" disabled={mutate.isPending}>保存</button>
        <button type="button" className="secondary-button" disabled={mutate.isPending || verifierUnavailable} onClick={() => action('/verify', { check_lossless: true, device_id: verifyDevice })}>重新验证</button>
        {detail.data.import_url && <button type="button" className="secondary-button" disabled={mutate.isPending || verifierUnavailable}
          onClick={() => action('/update', { refetch_url: true, verify_device_id: verifyDevice })}>从 URL 更新</button>}
        <button type="button" className="secondary-button" disabled={mutate.isPending} onClick={() => {
          if (!window.confirm('删除这个音源？')) return
          mutate.mutate({ path: '/api/music/sources/' + encodeURIComponent(detailID) + '/delete', body: { sync_affected_devices: removeSync } },
            { onSuccess: () => { setDetailID(''); setSelectedSources(selectedSources.filter(id => id !== detailID)) } })
        }}>删除</button>
      </div>
      <label><input type="checkbox" checked={removeSync} onChange={event => setRemoveSync(event.target.checked)} /> 删除时同步到已绑定节点</label>
    </form>}

    <h3>节点推送</h3>
    {nodes.isError && <p className="inline-error" role="alert">{errorText(nodes.error)}</p>}
    <form className="settings-form" onSubmit={push}>
      <label><input type="checkbox" checked={all} onChange={event => setAll(event.target.checked)} /> 所有 Windows 和 Android 节点</label>
      {nodes.data?.map(node => {
        const nodeSources = mergeNodeSources(node)
        const loadedCount = node.loaded_sources?.length ?? 0
        const desiredCount = node.desired_sources?.length ?? loadedCount
        const isSyncing = node.sync_state === 'pushing' || node.sync_state === 'pending_offline'
        return <div className="audio-list-row" key={node.device_id}>
          <label><input type="checkbox" checked={all || selectedDevices.includes(node.device_id)} disabled={all}
            onChange={() => toggle(node.device_id, selectedDevices, setSelectedDevices)} /> {node.device_name}</label>
          <span>{node.platform} · {node.conn_state === 'online' ? '在线' : '离线'} · {labels[node.sync_state] ?? node.sync_state}{node.detail ? ' · ' + node.detail : ''}</span>
          <div className="audio-node-actions">
            <button type="button" className="text-button" disabled={mutate.isPending} onClick={() => mutate.mutate({
              path: '/api/devices/' + encodeURIComponent(node.device_id) + '/music/resync', body: {},
            })}>重同步</button>
            {nodeSources.length > 0 && (desiredCount > 0 || !isSyncing) && <button type="button" className="text-button audio-danger-button"
              disabled={mutate.isPending} onClick={() => clearNode(node)}>清空</button>}
          </div>
          {nodeSources.length > 0 && <details>
            <summary>{loadedCount === desiredCount && nodeSources.length === loadedCount ? `已加载音源（${loadedCount}）` : `节点音源（已加载 ${loadedCount} / 目标 ${desiredCount}）`}</summary>
            {nodeSources.map(item => {
              const { loaded } = item
              const retry = !item.desired && node.sync_state === 'failed'
              const tag = retry ? '移除失败' : !item.desired ? '待节点移除' : !loaded ? '待节点加载' : ''
              const capabilities = Object.entries(loaded?.sources ?? {}).map(([platform, caps]) =>
                [platform, caps.qualitys?.join('/')].filter(Boolean).join(' ')).join(' · ')
              const detail = loaded && (loaded.error || capabilities || labels[loaded.state] || loaded.state)
              return <div className="audio-node-source-row" key={item.id}>
                <p className="settings-hint">{item.name}{tag && <span className="audio-source-tag">{tag}</span>}{detail && ' · ' + detail}</p>
                {(item.desired || !isSyncing) && <button type="button" className="text-button audio-danger-button"
                  disabled={mutate.isPending} onClick={() => removeNodeSource(node, item)}>{retry ? '重试移除' : '移除'}</button>}
              </div>
            })}
          </details>}
        </div>
      })}
      <label>推送方式<select value={pushMode} onChange={event => setPushMode(event.target.value)}>
        <option value="replace">替换</option><option value="merge">追加或更新</option><option value="clear">清空</option>
        <option value="remove">从所选节点移除</option>
      </select></label>
      <label><input type="checkbox" checked={offline} onChange={event => setOffline(event.target.checked)} /> 离线节点上线后同步</label>
      {!removing && <label><input type="checkbox" checked={force} onChange={event => setForce(event.target.checked)} /> 允许推送未通过验证的音源</label>}
      <button className="primary-button" disabled={mutate.isPending || (!all && !selectedDevices.length) || (pushMode !== 'clear' && !sourceSelection.length)}>
        {removing ? '移除所选音源' : '推送到节点'}
      </button>
    </form>
    {mutate.isError ? <p className="inline-error" role="alert">{errorText(mutate.error)}</p> : notice && <p role="status">{notice}</p>}
    <TTSSettings csrf={csrf} onDirty={onDirty} />
  </section>
}

function TTSSettings({ csrf, onDirty }: { csrf: string; onDirty?: (dirty: boolean) => void }) {
  const client = useQueryClient()
  const config = useQuery({ queryKey: keys.config, queryFn: () => request<VoiceSettings>('/api/tts/config') })
  const voices = useQuery({ queryKey: keys.voices, queryFn: () => request<Voice[]>('/api/tts/voices?locale=zh') })
  const [scope, setScope] = useState('')
  const [audioURL, setAudioURL] = useState('')
  const [previewText, setPreviewText] = useState('君不见，黄河之水天上来。')
  const [status, setStatus] = useState('')
  const url = useRef('')
  useEffect(() => () => { if (url.current) URL.revokeObjectURL(url.current) }, [])
  const device = config.data?.devices.find(node => node.device_id === scope)
  const selected = device?.config ?? config.data?.global
  const save = useMutation({
    mutationFn: (body: object) => request<Config>(
      scope ? '/api/devices/' + encodeURIComponent(scope) + '/tts/config' : '/api/tts/config', post(body, csrf)),
    onSuccess: async () => {
      setStatus('配置已保存')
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
  })
  const playPreview = (audio: Blob) => {
    if (url.current) URL.revokeObjectURL(url.current)
    url.current = URL.createObjectURL(audio)
    setAudioURL(url.current)
  }
  const online = useMutation({
    mutationFn: () => request<Voice[]>('/api/tts/voices?refresh=1&locale=zh'),
    onSuccess: result => client.setQueryData(keys.voices, result),
  })
  const values = (form: HTMLFormElement): Record<string, FormDataEntryValue | number | boolean> => {
    const body = Object.fromEntries(new FormData(form).entries())
    return { ...body, volume_pct: Number(body.volume_pct), push_online_devices: body.push_online_devices === 'on' }
  }
  const busy = save.isPending || preview.isPending || online.isPending
  const reset = () => {
    save.reset()
    preview.reset()
    online.reset()
    setStatus('')
  }
  const saveConfig = (body: object) => {
    reset()
    save.mutate(body)
  }
  return <section className="settings-form" aria-label="语音朗读音色">
    <h3>语音朗读</h3>
    {config.isError && <p role="alert" className="inline-error">{errorText(config.error)}</p>}
    <label>应用范围<select value={scope} disabled={busy} onChange={event => {
      reset()
      onDirty?.(false)
      if (url.current) URL.revokeObjectURL(url.current)
      url.current = ''
      setAudioURL('')
      setScope(event.target.value)
    }}>
      <option value="">全局默认</option>
      {config.data?.devices.map(node => <option key={node.device_id} value={node.device_id}>{node.device_name}</option>)}
    </select></label>
    {device && <p className="settings-hint">{device.inherit_global ? '跟随全局' : '设备独立配置'} · {device.synced ? '已同步' : (device.error || '待同步')}</p>}
    {selected && <form className="settings-form" key={scope + selected.config_sha256} onChange={() => onDirty?.(true)} onSubmit={event => {
      event.preventDefault()
      const data = values(event.currentTarget)
      if (device) {
        const changes = Object.fromEntries(ttsFields.filter(key => data[key] !== (selected[key] ?? '')).map(key => [key, data[key]]))
        if (Object.keys(changes).length === 0) {
          reset()
          return
        }
        saveConfig(changes)
      } else saveConfig(data)
    }}>
      <label>音色<input name="voice" list="ghosthand-tts-voices" defaultValue={selected.voice} required /></label>
      <datalist id="ghosthand-tts-voices">{voices.data?.map(voice => <option key={voice.id} value={voice.id}>{voice.short_name}</option>)}</datalist>
      <label>语速<input name="rate" defaultValue={selected.rate} required /></label>
      <label>音调<input name="pitch" defaultValue={selected.pitch} required /></label>
      <label>音量<input name="volume_pct" type="number" min={0} max={100} defaultValue={selected.volume_pct} required /></label>
      <label>朗读时的音乐<select name="music_policy" defaultValue={selected.music_policy}>
        <option value="pause">暂停音乐</option><option value="duck">压低至 15%</option><option value="keep">保持播放</option>
      </select></label>
      <label>屏幕提示<select name="marquee_mode" defaultValue={selected.marquee_mode}>
        <option value="flash_then_banner">闪烁后保留提示</option><option value="full">持续边框</option><option value="banner_only">仅提示框</option><option value="silent">关闭悬浮提示</option>
      </select></label>
      <details>
        <summary>合成服务与协议参数</summary>
        <div className="audio-protocol-fields">
          <label>合成方式<select name="provider" defaultValue={selected.provider}>
            <option value="edge_tts">Edge-TTS</option><option value="server_proxy">服务端代理</option><option value="openai_compatible">OpenAI 兼容接口</option>
          </select></label>
          <label>合成地址<input name="edge_endpoint" defaultValue={selected.edge_endpoint} required /></label>
          <label>客户端令牌<input name="edge_client_token" type="password" autoComplete="off" defaultValue={selected.edge_client_token} /></label>
          <label>Chromium 版本<input name="edge_chromium_ver" defaultValue={selected.edge_chromium_ver} /></label>
          <label>Sec-MS-GEC-Version<input name="edge_sec_gec_ver" defaultValue={selected.edge_sec_gec_ver} /></label>
          <label>HTTP 代理<input name="proxy_url" type="url" defaultValue={selected.proxy_url} /></label>
        </div>
      </details>
      {!device && <label><input name="push_online_devices" type="checkbox" defaultChecked /> 立即同步在线节点</label>}
      <div className="audio-button-row">
        <button className="primary-button" disabled={busy}>保存音色</button>
        {device && !device.inherit_global && <button type="button" className="secondary-button" onClick={() => saveConfig({ inherit_global: true })} disabled={busy}>恢复跟随全局</button>}
        <button type="button" className="secondary-button" disabled={busy} onClick={event => {
          const form = event.currentTarget.form
          if (!form) return
          const data = new FormData(form)
          reset()
          const fields = ['voice', 'rate', 'pitch', 'provider', 'edge_endpoint', 'edge_client_token', 'edge_chromium_ver', 'edge_sec_gec_ver', 'proxy_url']
          const overrides = Object.fromEntries(fields.map(field => [field, data.get(field)]))
          preview.mutate({ ...overrides, device_id: scope, text: previewText }, { onSuccess: playPreview })
        }}>试听</button>
        <button type="button" className="text-button" disabled={busy} onClick={() => { reset(); online.mutate() }}>刷新在线音色</button>
      </div>
    </form>}
    <label>试听文本<input value={previewText} maxLength={300} onChange={event => setPreviewText(event.target.value)} /></label>
    {audioURL && <audio src={audioURL} controls autoPlay />}
    {(save.isError || preview.isError || online.isError) && <p className="inline-error" role="alert">{errorText(save.error ?? preview.error ?? online.error)}</p>}
    {status && <p role="status">{status}</p>}
  </section>
}

