import { useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { LoaderCircle, Pencil, Plus, Trash2 } from 'lucide-react'
import { devicesKey, errorText } from '../../api'
import {
  formatEndpoint,
  probePresetsKey,
  probeService,
  ProbeServerUnsupportedError,
} from '../../services/probes'
import type { ProbeFamily, ProbeTargetPreset, ProbeTargetPresetInput } from '../../services/probes'
import { isDevMockEnabled, setDevMockEnabled } from '../../mocks/probes'

const PRESET_COLORS = [
  '#38bdf8',
  '#fb923c',
  '#facc15',
  '#34d399',
  '#c084fc',
  '#f472b6',
  '#60a5fa',
  '#a3e635',
]

export function ProbePresetSettings({
  csrf,
  onDirty,
  onToggleMock,
}: {
  csrf: string
  onDirty: (dirty: boolean) => void
  onToggleMock: () => void
}) {
  const client = useQueryClient()
  const [mockOn, setMockOn] = useState(isDevMockEnabled)
  const [editing, setEditing] = useState<'closed' | 'create' | ProbeTargetPreset>('closed')
  const [feedback, setFeedback] = useState<{ ok: boolean; text: string } | null>(null)

  const [label, setLabel] = useState('')
  const [host, setHost] = useState('')
  const [port, setPort] = useState('443')
  const [family, setFamily] = useState<ProbeFamily>('auto')
  const [intervalSec, setIntervalSec] = useState('15')
  const [timeoutMs, setTimeoutMs] = useState('2000')
  const [color, setColor] = useState(PRESET_COLORS[0])

  const query = useQuery({
    queryKey: probePresetsKey,
    queryFn: ({ signal }) => probeService.listPresets(signal),
    retry: false,
  })

  const presets = query.data ?? []

  function openCreate() {
    setFeedback(null)
    setLabel('')
    setHost('')
    setPort('443')
    setFamily('auto')
    setIntervalSec('15')
    setTimeoutMs('2000')
    setColor(PRESET_COLORS[presets.length % PRESET_COLORS.length])
    setEditing('create')
    onDirty(true)
  }

  function openEdit(preset: ProbeTargetPreset) {
    setFeedback(null)
    setLabel(preset.label)
    setHost(preset.host)
    setPort(String(preset.port))
    setFamily(preset.family)
    setIntervalSec(String(Math.max(5, Math.round(preset.interval_ms / 1000))))
    setTimeoutMs(String(preset.timeout_ms))
    setColor(preset.color || PRESET_COLORS[0])
    setEditing(preset)
    onDirty(true)
  }

  function closeEditor() {
    setEditing('closed')
    onDirty(false)
  }

  const createMut = useMutation({
    mutationFn: (input: ProbeTargetPresetInput) => probeService.createPreset(input, csrf),
    onSuccess: () => {
      closeEditor()
      setFeedback({ ok: true, text: '已添加到全局 TCPing 目标库。前往任意设备探针页即可勾选启用。' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
    },
    onError: err => setFeedback({ ok: false, text: errorText(err) }),
  })

  const updateMut = useMutation({
    mutationFn: ({ id, input }: { id: string; input: ProbeTargetPresetInput }) =>
      probeService.updatePreset(id, input, csrf),
    onSuccess: () => {
      closeEditor()
      setFeedback({ ok: true, text: '全局 TCPing 目标已更新，并已自动同步至所有已绑定设备。' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => setFeedback({ ok: false, text: errorText(err) }),
  })

  const deleteMut = useMutation({
    mutationFn: (id: string) => probeService.deletePreset(id, csrf),
    onSuccess: () => {
      setFeedback({ ok: true, text: '已删除全局 TCPing 目标，并从绑定设备退役该目标。' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => setFeedback({ ok: false, text: errorText(err) }),
  })

  const busy = createMut.isPending || updateMut.isPending || deleteMut.isPending

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setFeedback(null)
    const trimmedLabel = label.trim()
    const trimmedHost = host.trim()
    const portNum = Number(port)
    const intervalNum = Math.round(Number(intervalSec) * 1000)
    const timeoutNum = Math.round(Number(timeoutMs))

    if (!trimmedLabel) {
      setFeedback({ ok: false, text: '请输入目标名称（例如：广州联通、Google）。' })
      return
    }
    if (!trimmedHost) {
      setFeedback({ ok: false, text: '请输入主机域名或 IP 地址。' })
      return
    }
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
      setFeedback({ ok: false, text: '端口必须为 1–65535 之间的整数。' })
      return
    }
    if (!Number.isFinite(intervalNum) || intervalNum < 5000 || intervalNum > 3600000) {
      setFeedback({ ok: false, text: '检测周期必须在 5–3600 秒之间。' })
      return
    }
    if (!Number.isFinite(timeoutNum) || timeoutNum < 250 || timeoutNum > 10000 || timeoutNum >= intervalNum) {
      setFeedback({ ok: false, text: '超时时间需在 250–10000 ms 且小于检测周期。' })
      return
    }

    const payload: ProbeTargetPresetInput = {
      label: trimmedLabel,
      host: trimmedHost,
      port: portNum,
      family,
      interval_ms: intervalNum,
      timeout_ms: timeoutNum,
      color,
    }
    if (editing === 'create') {
      createMut.mutate(payload)
    } else if (editing !== 'closed') {
      updateMut.mutate({ id: editing.preset_id, input: payload })
    }
  }

  return (
    <div className="settings-form probe-preset-settings">
      <div className="probe-preset-header">
        <div>
          <h3>全局 TCPing 监测目标库</h3>
          <p className="settings-hint">
            在此集中维护常用的 TCPing 目标地址（仅 TCPing 协议）。各节点设备可在探针页直接勾选使用，也支持在单台设备上额外自定义目标。
          </p>
        </div>
        <button
          type="button"
          className="primary-button"
          disabled={busy || editing === 'create'}
          onClick={openCreate}
        >
          <Plus size={15} aria-hidden="true" /> 添加 TCPing 目标
        </button>
      </div>

      {feedback && (
        <p className={feedback.ok ? 'inline-success' : 'inline-error'} role="status">
          {feedback.text}
        </p>
      )}

      {editing !== 'closed' && (
        <form className="target-editor-form" onSubmit={handleSubmit}>
          <div className="target-editor-head">
            <h4>{editing === 'create' ? '新增全局 TCPing 目标' : `编辑「${editing.label}」`}</h4>
            {editing !== 'create' && (
              <span className="settings-hint">修改地址/端口/超时后将自动同步到所有已绑定设备并保留旧历史曲线。</span>
            )}
          </div>
          <div className="target-editor-grid">
            <label>
              <span>名称</span>
              <input
                type="text"
                value={label}
                maxLength={80}
                placeholder="例如：广州联通 / Google"
                onChange={e => setLabel(e.target.value)}
                required
              />
            </label>
            <label>
              <span>主机 / IP</span>
              <input
                type="text"
                value={host}
                maxLength={253}
                placeholder="例如：223.5.5.5 或 example.com"
                onChange={e => setHost(e.target.value)}
                required
              />
            </label>
            <label>
              <span>TCP 端口</span>
              <input
                type="number"
                min={1}
                max={65535}
                value={port}
                onChange={e => setPort(e.target.value)}
                required
              />
            </label>
            <label>
              <span>地址族</span>
              <select value={family} onChange={e => setFamily(e.target.value as ProbeFamily)}>
                <option value="auto">自动（IPv4/IPv6）</option>
                <option value="ipv4">仅 IPv4</option>
                <option value="ipv6">仅 IPv6</option>
              </select>
            </label>
            <label>
              <span>检测周期（秒）</span>
              <input
                type="number"
                min={5}
                max={3600}
                value={intervalSec}
                onChange={e => setIntervalSec(e.target.value)}
              />
            </label>
            <label>
              <span>超时（ms）</span>
              <input
                type="number"
                min={250}
                max={10000}
                value={timeoutMs}
                onChange={e => setTimeoutMs(e.target.value)}
              />
            </label>
          </div>
          <div className="preset-color-row">
            <span>曲线颜色</span>
            <div className="preset-color-swatches">
              {PRESET_COLORS.map(swatch => (
                <button
                  key={swatch}
                  type="button"
                  className={'preset-color-swatch' + (color.toLowerCase() === swatch ? ' is-active' : '')}
                  style={{ backgroundColor: swatch }}
                  aria-label={`选择颜色 ${swatch}`}
                  onClick={() => setColor(swatch)}
                />
              ))}
              <input
                type="color"
                className="preset-color-input"
                value={color}
                onChange={e => setColor(e.target.value)}
                aria-label="自定义曲线颜色"
              />
            </div>
          </div>
          <div className="target-editor-actions">
            <button type="button" className="secondary-button" onClick={closeEditor} disabled={busy}>
              取消
            </button>
            <button type="submit" className="primary-button" disabled={busy}>
              {busy ? '保存中…' : editing === 'create' ? '保存到全局库' : '保存并同步设备'}
            </button>
          </div>
        </form>
      )}

      {query.isPending && (
        <p className="settings-hint" role="status">
          <LoaderCircle size={15} className="spin" /> 正在加载全局 TCPing 目标库…
        </p>
      )}
      {query.error instanceof ProbeServerUnsupportedError && (
        <p className="inline-error">当前服务端版本暂未提供全局 TCPing 目标库接口。</p>
      )}
      {query.isError && !(query.error instanceof ProbeServerUnsupportedError) && (
        <p className="inline-error">{errorText(query.error)}</p>
      )}

      {!query.isPending && !query.isError && presets.length === 0 && (
        <p className="probe-empty-note">
          尚未添加任何全局 TCPing 地址。点击上方「添加 TCPing 目标」创建常用探测点（如广州联通、广州移动、Cloudflare、Google 等）。
        </p>
      )}

      {presets.length > 0 && (
        <div className="probe-preset-list">
          {presets.map(preset => (
            <div key={preset.preset_id} className="probe-preset-item">
              <span className="preset-color-dot" style={{ backgroundColor: preset.color }} />
              <div className="probe-preset-meta">
                <strong>{preset.label}</strong>
                <span>
                  <code>{formatEndpoint(preset.host, preset.port)}</code>
                  {' · '}{preset.family.toUpperCase()}
                  {' · '}{Math.round(preset.interval_ms / 1000)}s / {preset.timeout_ms}ms
                  {' · '}已绑定 {preset.bound_devices} 台设备
                </span>
              </div>
              <div className="probe-preset-actions">
                <button
                  type="button"
                  className="secondary-button icon-text-btn"
                  disabled={busy}
                  onClick={() => openEdit(preset)}
                >
                  <Pencil size={13} aria-hidden="true" /> 编辑
                </button>
                <button
                  type="button"
                  className="secondary-button icon-text-btn is-danger-text"
                  disabled={busy}
                  onClick={() => {
                    if (window.confirm(`确定删除全局 TCPing 目标「${preset.label}」吗？已绑定的 ${preset.bound_devices} 台设备将停止探测此目标。`)) {
                      deleteMut.mutate(preset.preset_id)
                    }
                  }}
                >
                  <Trash2 size={13} aria-hidden="true" /> 删除
                </button>
              </div>
            </div>
          ))}
        </div>
      )}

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
