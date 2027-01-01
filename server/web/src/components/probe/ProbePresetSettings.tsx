import { useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Pencil, Plus, Trash2 } from 'lucide-react'
import { devicesKey, errorText } from '../../api'
import {
  formatEndpoint,
  probePresetsKey,
  probeService,
  ProbeServerUnsupportedError,
} from '../../services/probes'
import type { ProbeFamily, ProbeTargetPreset, ProbeTargetPresetInput } from '../../services/probes'
import { isDevMockEnabled, setDevMockEnabled } from '../../mocks/probes'
import { notifications } from '../../ui/Toast'
import {
  MfAlert,
  MfBadge,
  MfButton,
  MfField,
  MfInput,
  MfModal,
  MfSelect,
  MfSpinner,
  MfSwitch,
} from '../../ui/Primitives'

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
  const [deletingPreset, setDeletingPreset] = useState<ProbeTargetPreset | null>(null)
  const [formError, setFormError] = useState('')

  const [label, setLabel] = useState('')
  const [host, setHost] = useState('')
  const [port, setPort] = useState<string>('443')
  const [family, setFamily] = useState<ProbeFamily>('auto')
  const [intervalSec, setIntervalSec] = useState<string>('15')
  const [timeoutMs, setTimeoutMs] = useState<string>('2000')
  const [color, setColor] = useState(PRESET_COLORS[0])

  const query = useQuery({
    queryKey: probePresetsKey,
    queryFn: ({ signal }) => probeService.listPresets(signal),
    retry: false,
  })

  const presets = query.data ?? []

  function openCreate() {
    setFormError('')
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
    setFormError('')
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
    setFormError('')
    onDirty(false)
  }

  const createMut = useMutation({
    mutationFn: (input: ProbeTargetPresetInput) => probeService.createPreset(input, csrf),
    onSuccess: () => {
      closeEditor()
      notifications.show({ message: '已添加到全局 TCPing 库', color: 'teal' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
    },
    onError: err => setFormError(errorText(err)),
  })

  const updateMut = useMutation({
    mutationFn: ({ id, input }: { id: string; input: ProbeTargetPresetInput }) =>
      probeService.updatePreset(id, input, csrf),
    onSuccess: () => {
      closeEditor()
      notifications.show({ message: '已更新并同步至绑定设备', color: 'teal' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: ['probe-config'] })
      void client.invalidateQueries({ queryKey: ['probe-series'] })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => setFormError(errorText(err)),
  })

  const deleteMut = useMutation({
    mutationFn: (id: string) => probeService.deletePreset(id, csrf),
    onSuccess: () => {
      setDeletingPreset(null)
      notifications.show({ message: '已删除全局目标', color: 'teal' })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: ['probe-config'] })
      void client.invalidateQueries({ queryKey: ['probe-series'] })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => {
      setDeletingPreset(null)
      notifications.show({ message: errorText(err), color: 'red' })
    },
  })

  const busy = createMut.isPending || updateMut.isPending || deleteMut.isPending

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setFormError('')
    const trimmedLabel = label.trim()
    const trimmedHost = host.trim()
    const portNum = Number(port)
    const intervalNum = Math.round(Number(intervalSec) * 1000)
    const timeoutNum = Math.round(Number(timeoutMs))

    if (!trimmedLabel) {
      setFormError('请输入目标名称。')
      return
    }
    if (!trimmedHost) {
      setFormError('请输入主机或 IP。')
      return
    }
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
      setFormError('端口须为 1–65535。')
      return
    }
    if (!Number.isFinite(intervalNum) || intervalNum < 5000 || intervalNum > 3600000) {
      setFormError('检测周期须为 5–3600 秒。')
      return
    }
    if (!Number.isFinite(timeoutNum) || timeoutNum < 250 || timeoutNum > 10000 || timeoutNum >= intervalNum) {
      setFormError('超时须为 250–10000 ms 且小于检测周期。')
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
    <div className="flex flex-col gap-4">
      <div className="flex items-center justify-between flex-wrap gap-2">
        <div className="text-[14px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
          全局 TCPing 目标库
        </div>
        <MfButton
          size="sm"
          variant="primary"
          leftIcon={<Plus size={14} />}
          disabled={busy || editing === 'create'}
          onClick={openCreate}
        >
          添加目标
        </MfButton>
      </div>

      {editing !== 'closed' && (
        <div className="mf-card-subtle">
          <form onSubmit={handleSubmit} className="flex flex-col gap-3">
            <div className="text-[13.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
              {editing === 'create' ? '新增全局目标' : `编辑：${editing.label}`}
            </div>

            <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
              <MfInput
                label="名称"
                placeholder="广州联通"
                maxLength={80}
                required
                value={label}
                onChange={e => setLabel(e.currentTarget.value)}
              />
              <MfInput
                label="主机 / IP"
                placeholder="223.5.5.5"
                maxLength={253}
                required
                value={host}
                onChange={e => setHost(e.currentTarget.value)}
              />
              <MfInput
                type="number"
                label="TCP 端口"
                min={1}
                max={65535}
                required
                value={port}
                onChange={e => setPort(e.currentTarget.value)}
              />
              <MfSelect
                label="地址族"
                value={family}
                onChange={e => setFamily(e.currentTarget.value as ProbeFamily)}
                options={[
                  { value: 'auto', label: '自动' },
                  { value: 'ipv4', label: 'IPv4' },
                  { value: 'ipv6', label: 'IPv6' },
                ]}
              />
              <MfInput
                type="number"
                label="周期 (秒)"
                min={5}
                max={3600}
                value={intervalSec}
                onChange={e => setIntervalSec(e.currentTarget.value)}
              />
              <MfInput
                type="number"
                label="超时 (ms)"
                min={250}
                max={10000}
                value={timeoutMs}
                onChange={e => setTimeoutMs(e.currentTarget.value)}
              />
            </div>

            <MfField label="曲线颜色">
              <div className="flex items-center flex-wrap gap-2">
                <div className="flex items-center gap-1.5">
                  {PRESET_COLORS.map(swatch => (
                    <button
                      key={swatch}
                      type="button"
                      aria-label={`选择颜色 ${swatch}`}
                      onClick={() => setColor(swatch)}
                      className="w-6 h-6 rounded-full cursor-pointer transition-transform"
                      style={{
                        background: swatch,
                        border: color.toLowerCase() === swatch.toLowerCase()
                          ? '2px solid var(--mf-ink)'
                          : '2px solid transparent',
                        transform: color.toLowerCase() === swatch.toLowerCase() ? 'scale(1.1)' : undefined,
                      }}
                    />
                  ))}
                </div>
                <div className="flex items-center gap-1.5">
                  <input
                    type="color"
                    aria-label="自定义曲线颜色"
                    value={/^#[0-9a-fA-F]{6}$/.test(color) ? color : PRESET_COLORS[0]}
                    onChange={e => setColor(e.currentTarget.value)}
                    className="w-8 h-8 rounded-[8px] border p-0.5 cursor-pointer bg-transparent"
                    style={{ borderColor: 'var(--mf-border)' }}
                  />
                  <input
                    type="text"
                    value={color}
                    onChange={e => setColor(e.currentTarget.value)}
                    className="mf-field-input !w-[108px]"
                    style={{ fontFamily: 'var(--mf-mono)' }}
                    aria-label="颜色色值"
                  />
                </div>
              </div>
            </MfField>

            {formError && <MfAlert tone="danger">{formError}</MfAlert>}

            <div className="flex items-center justify-end gap-2">
              <MfButton size="sm" onClick={closeEditor} disabled={busy}>
                取消
              </MfButton>
              <MfButton size="sm" variant="primary" type="submit" loading={busy}>
                保存
              </MfButton>
            </div>
          </form>
        </div>
      )}

      {query.isPending && (
        <div className="py-4 flex items-center justify-center">
          <MfSpinner size={18} />
        </div>
      )}
      {query.error instanceof ProbeServerUnsupportedError && (
        <MfAlert tone="warn">当前服务端暂不支持全局 TCPing 目标库</MfAlert>
      )}
      {query.isError && !(query.error instanceof ProbeServerUnsupportedError) && (
        <MfAlert tone="danger">{errorText(query.error)}</MfAlert>
      )}

      {!query.isPending && !query.isError && presets.length === 0 && (
        <div className="py-6 text-center text-[13px]" style={{ color: 'var(--mf-muted)' }}>
          暂无全局目标
        </div>
      )}

      {presets.length > 0 && (
        <div className="flex flex-col gap-2">
          {presets.map(preset => (
            <div
              key={preset.preset_id}
              className="mf-card-subtle flex items-center justify-between flex-wrap gap-2 !py-2.5 !px-3.5"
            >
              <div className="flex items-center flex-wrap gap-2 min-w-0 flex-1">
                <span
                  className="inline-block w-2.5 h-2.5 rounded-full flex-none"
                  style={{ background: preset.color }}
                />
                <span className="text-[13.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                  {preset.label}
                </span>
                <code
                  className="text-[12px] px-1.5 py-0.5 rounded-[6px]"
                  style={{ fontFamily: 'var(--mf-mono)', background: 'var(--mf-card)', color: 'var(--mf-ink)' }}
                >
                  {formatEndpoint(preset.host, preset.port)}
                </code>
                <MfBadge size="sm" tone="muted">{preset.family.toUpperCase()}</MfBadge>
                <span className="text-[12px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                  {Math.round(preset.interval_ms / 1000)}s · {preset.bound_devices} 台设备
                </span>
              </div>
              <div className="flex items-center gap-1 flex-none">
                <button
                  type="button"
                  className="mf-icon-btn sm ghost"
                  title="编辑"
                  aria-label="编辑"
                  disabled={busy}
                  onClick={() => openEdit(preset)}
                >
                  <Pencil size={14} />
                </button>
                <button
                  type="button"
                  className="mf-icon-btn sm ghost"
                  title="删除"
                  aria-label="删除"
                  disabled={busy}
                  style={{ color: 'var(--mf-danger-fg)' }}
                  onClick={() => setDeletingPreset(preset)}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            </div>
          ))}
        </div>
      )}

      {import.meta.env.DEV && (
        <div className="pt-2 border-t" style={{ borderColor: 'var(--mf-border)' }}>
          <MfSwitch
            label="开发模式 Mock 夹具"
            checked={mockOn}
            onChange={next => {
              setMockOn(next)
              setDevMockEnabled(next)
              onToggleMock()
            }}
          />
        </div>
      )}

      <MfModal
        opened={Boolean(deletingPreset)}
        onClose={() => !deleteMut.isPending && setDeletingPreset(null)}
        title={deletingPreset ? `删除「${deletingPreset.label}」` : ''}
        size="sm"
      >
        {deletingPreset && (
          <div className="flex flex-col gap-4">
            <div className="text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
              已绑定的 {deletingPreset.bound_devices} 台设备将停止探测此目标，并删除其历史记录。
            </div>
            <div className="flex items-center justify-end gap-2">
              <MfButton
                size="sm"
                disabled={deleteMut.isPending}
                onClick={() => setDeletingPreset(null)}
              >
                取消
              </MfButton>
              <MfButton
                size="sm"
                variant="danger-solid"
                loading={deleteMut.isPending}
                onClick={() => deleteMut.mutate(deletingPreset.preset_id)}
              >
                确认删除
              </MfButton>
            </div>
          </div>
        )}
      </MfModal>
    </div>
  )
}
