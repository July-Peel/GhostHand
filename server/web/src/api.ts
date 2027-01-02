export type Session = { csrf_token: string; expires_at: number }
export type SystemSettings = {
  webdav: { url: string; username: string; password: string }
  llm: { base_url: string; model: string; api_key: string; instructions: string; default_instructions: string; compact_threshold: number; max_brain_steps: number }
}

export const FREE_CHAT_ID = '__chat__'

export type Command = { slash: string; title: string; capability: 'device.info' | 'device.battery' | 'screen.capture' }
export type DeviceCardBarPoint = {
  ts: number
  outcome: 'ok' | 'timeout' | 'refused' | 'connect_error' | 'dns_error' | 'local_error'
  latency_ms: number | null
}

export type DeviceCardTargetSummary = {
  target_id: string
  preset_id?: string | null
  label: string
  endpoint: string
  color: string
  latest_outcome: 'ok' | 'timeout' | 'refused' | 'connect_error' | 'dns_error' | 'local_error' | null
  current_latency_us: number | null
  last_ok_latency_us: number | null
  timeout_rate_pct: number | null
  failure_rate_pct?: number | null
  recent_bars: DeviceCardBarPoint[]
}

export type DeviceProbeHostSnapshot = {
  revision: number
  sample_no: number
  sampled_at: number
  received_at: number
  period_ms: number
  counter_epoch: string
  cpu_pct: number | null
  mem_used_bytes: string | null
  mem_total_bytes: string | null
  disk_used_bytes: string | null
  disk_total_bytes: string | null
  rx_total_bytes: string | null
  tx_total_bytes: string | null
  rx_bps: number | null
  tx_bps: number | null
  uptime_s: number | null
  today_rx_bytes?: string | null
  today_tx_bytes?: string | null
  month_rx_bytes?: string | null
  month_tx_bytes?: string | null
  traffic_total_rx_bytes?: string | null
  traffic_total_tx_bytes?: string | null
}

export type DeviceProbeSummary = {
  supported: boolean
  host_supported?: boolean
  enabled: boolean
  host_enabled?: boolean
  status: 'unsupported' | 'disabled' | 'pending' | 'running' | 'stale' | 'error'
  reason?: string | null
  revision: number
  applied_revision: number | null
  last_sample_at: number | null
  tcp_summary?: {
    enabled_target_count: number
    abnormal_target_count: number
    representative_target_id: string | null
    representative_label: string | null
    representative_endpoint: string | null
    latest_outcome: 'ok' | 'timeout' | 'refused' | 'connect_error' | 'dns_error' | 'local_error' | null
    current_latency_us: number | null
    last_ok_at: number | null
    last_ok_latency_us: number | null
    timeout_rate_pct: number | null
    failure_rate_pct?: number | null
    timeout_n: number
    connection_n: number
    window_ms?: number
    sparkline_ms: (number | null)[]
  } | null
  targets?: DeviceCardTargetSummary[]
  latest_host?: DeviceProbeHostSnapshot | null
}

export type Device = {
  id: string
  name: string
  platform: 'windows' | 'android' | 'linux' | 'chat'
  arch: string
  os_version: string
  group: string
  conn_state: 'online' | 'unstable' | 'sleeping' | 'offline'
  helper_state: 'ready' | 'restarting' | 'unavailable' | 'none'
  desktop_state: 'unlocked' | 'locked' | 'screen_off' | 'no_session' | 'headless'
  task_state: 'idle' | 'running' | 'waiting_user'
  battery_pct: number | null
  charging: boolean | null
  last_seen_at: number
  task_protocol: boolean
  is_demo: boolean
  auto_approve: boolean
  ssh_managed?: boolean
  revoked?: boolean
  sort_order?: number
  probe?: DeviceProbeSummary
  music_download_manage?: boolean
}

export type TaskCard = {
  id: string
  source?: 'quick' | 'brain' | 'chat'
  title: string
  state: 'queued' | 'dispatched' | 'running' | 'paused' | 'waiting_user' | 'cancelling' | 'succeeded' | 'cancelled' | 'expired' | 'failed' | 'unknown'
  step_index: number
  step_total: number
  step_name: string
  started_at: number | null
  finished_at: number | null
  expires_at: number
  lane: 'ui' | 'bg'
  elapsed_ms: number
  error_code?: string
  control?: Exclude<TaskAction, 'retry'>
  cancel_at: number | null
  stalled: boolean
  timeline: { seq: number; step_key: string; step_name: string; detail: string; status: string; elapsed_ms: number; attempt: number; created_at: number }[]
}

export type TaskAction = 'pause' | 'resume' | 'cancel' | 'force' | 'retry'
export type MediaCard = { id: string; name: string; size: number; device_name?: string }
export type UserMediaPayload = { attachments: MediaCard[] }
export type ConfirmCard = {
  id: string
  task_id: string
  summary: string
  risk_action: string
  manual_only?: boolean
  target_device_id?: string
  attachment_id?: string
  device_name?: string
  decision: 'pending' | 'approved' | 'denied' | 'cancelled'
}

export type StatusCard = Pick<Device, 'battery_pct' | 'charging' | 'os_version' | 'arch' | 'desktop_state'> & {
  title: string
  memory?: { total_bytes: number; available_bytes: number }
  android?: {
    helper_state: Device['helper_state']
    root_manager: string
    battery_temp_c?: number
    cpu_pct?: number
    logical_cpu_count: number
    memory?: { total_bytes: number; available_bytes: number }
    disks?: { drive: string; total_bytes: number; free_bytes: number }[]
    local_ips?: string[]
  }
}

type MessageBase = { id: number; sender: 'user' | 'agent' | 'system'; text: string; created_at: number }
export type Message = MessageBase & (
  | { type: 'text'; payload?: UserMediaPayload }
  | { type: 'system' }
  | { type: 'task_card'; payload: TaskCard }
  | { type: 'status_card'; payload: StatusCard }
  | { type: 'media'; payload: MediaCard }
  | { type: 'confirm_card'; payload: ConfirmCard }
)
export type MessagePage = {
  messages: Message[]
  has_older: boolean
  llm_session?: { session_tokens: number; cached_tokens: number; cache_hit_rate: number; compaction_count: number }
}
export type DevicesResponse = {
  devices: Device[]
  commands: Command[]
  free_chat: { enabled: boolean; model: string; task_state: Device['task_state'] }
}

export class ApiError extends Error {
  constructor(public status: number, message: string) {
    super(message)
  }
}

export function requestError(path: string, status: number, body: { error?: string } | null): ApiError {
  if (status === 401 && path !== '/api/login' && path !== '/api/session') {
    window.dispatchEvent(new Event('ghosthand:unauthorized'))
  }
  const fallback = status === 413
    ? '上传文件体积超出服务端或反向代理限制（HTTP 413）。'
    : '无法完成请求，请稍后重试。'
  return new ApiError(status, body?.error ?? fallback)
}

let pendingVerification: Promise<boolean> | undefined

export function verifyAccess() {
  if (!pendingVerification) {
    pendingVerification = new Promise<boolean>(resolve => {
      const handled = !window.dispatchEvent(new CustomEvent('ghosthand:verify', { cancelable: true, detail: resolve }))
      if (!handled) resolve(false)
    }).finally(() => { pendingVerification = undefined })
  }
  return pendingVerification
}

export async function request<T>(path: string, init?: RequestInit): Promise<T> {
  let response = await fetch(path, init)
  // The server issues 428 only before the protected handler runs.
  if (response.status === 428 && path !== '/api/session/verify' && !init?.signal?.aborted) {
    if (!await verifyAccess()) throw new ApiError(428, '已取消验证，本次操作未执行。')
    response = await fetch(path, init)
  }
  if (!response.ok) {
    const body = await response.json().catch(() => null) as { error?: string } | null
    throw requestError(path, response.status, body)
  }
  if (response.status === 204) return undefined as T
  return await response.json() as T
}

export function post(body: object, token?: string): RequestInit {
  return {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      ...(token ? { 'X-CSRF-Token': token } : {}),
    },
    body: JSON.stringify(body),
  }
}

const devicePath = (id: string) => '/api/devices/' + encodeURIComponent(id)

export const sessionKey = ['session'] as const
export const settingsKey = ['settings'] as const
export const devicesKey = ['devices'] as const
export const messagesKey = (id: string) => ['messages', id] as const

export const api = {
  async session(signal: AbortSignal): Promise<Session | null> {
    try {
      return await request<Session>('/api/session', { signal })
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) return null
      throw error
    }
  },
  login: (password: string, new_password?: string, remember = false) =>
    request<Session>('/api/login', post({ password, new_password, remember })),
  activity: (csrf: string) => request<void>('/api/session/activity', post({}, csrf)),
  verify: (password: string, csrf: string) => request<void>('/api/session/verify', post({ password }, csrf)),
  securityEvents: (signal: AbortSignal) =>
    request<{ action: string; time: number; ip?: string; ua?: string; route?: string }[]>('/api/security/events', { signal }),
  logout: (csrf: string) => request<void>('/api/logout', post({}, csrf)),
  settings: (signal: AbortSignal) => request<SystemSettings>('/api/settings', { signal }),
  mcpTokenStatus: (signal: AbortSignal) => request<{ created_at: number }>('/api/settings/mcp', { signal }),
  changeMCPToken: (action: 'issue' | 'revoke', csrf: string) => request<{ created_at: number; token?: string }>(
    '/api/settings/mcp', post({ action }, csrf),
  ),
  changePassword: (current: string, password: string, csrf: string) => request<void>(
    '/api/settings/password', post({ current_password: current, new_password: password }, csrf),
  ),
  saveWebDAV: (url: string, username: string, password: string, csrf: string) => request<void>(
    '/api/settings/webdav', post({ url, username, password }, csrf),
  ),
  saveLLM: (baseURL: string, model: string, key: string, instructions: string, compactThreshold: number, maxBrainSteps: number, csrf: string) => request<void>(
    '/api/settings/llm', post({ base_url: baseURL, model, api_key: key, instructions, compact_threshold: compactThreshold, max_brain_steps: maxBrainSteps }, csrf),
  ),
  listModels: (baseURL: string, key: string, csrf: string) => request<{ models: string[] }>(
    '/api/settings/llm/models', post({ base_url: baseURL, api_key: key }, csrf),
  ),
  devices: (signal: AbortSignal) => request<DevicesResponse>('/api/devices', { signal }),
  reorderDevices: (deviceIds: string[], csrf: string) =>
    request<void>('/api/devices/reorder', post({ device_ids: deviceIds }, csrf)),
  renameDevice: (id: string, name: string, csrf: string) =>
    request<{ id: string; name: string }>(devicePath(id) + '/rename', post({ name }, csrf)),
  messages: (id: string, before: number, signal: AbortSignal) => request<MessagePage>(
    devicePath(id) + '/messages' + (before ? '?before=' + before : ''), { signal },
  ),
  send: (id: string, text: string, csrf: string, files?: File[]) => {
    const path = devicePath(id) + '/messages'
    if (!files?.length) return request<void>(path, post({ text }, csrf))
    const body = new FormData()
    body.set('text', text)
    for (const file of files) body.append('images', file)
    return request<void>(path, { method: 'POST', headers: { 'X-CSRF-Token': csrf }, body })
  },
  clearMessages: (id: string, csrf: string) => request<void>(devicePath(id) + '/messages/clear', post({}, csrf)),
  taskControl: (id: string, task: string, action: TaskAction, csrf: string) => request<void>(
    devicePath(id) + '/tasks/' + encodeURIComponent(task) + '/' + action, post({}, csrf),
  ),
  attachment: (id: string, variant: 'thumb' | 'content') => '/api/attachments/' + encodeURIComponent(id) + '/' + variant,
  confirm: (device: string, id: string, approve: boolean, csrf: string) => request<void>(
    devicePath(device) + '/confirmations/' + encodeURIComponent(id) + '/decision', post({ approve }, csrf),
  ),
  setDevicePolicy: (device: string, autoApprove: boolean, csrf: string) => request<void>(
    devicePath(device) + '/policy', post({ auto_approve: autoApprove }, csrf),
  ),
}

export const errorText = (error: unknown) =>
  error instanceof ApiError ? error.message : '连接中断，请检查网络后重试。'
