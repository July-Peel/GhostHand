import { useState } from 'react'
import type { FormEvent } from 'react'
import type { ProbeFamily, ProbeTarget, ProbeTargetMutationInput } from '../../services/probes'

/** Inline target editor rendered directly inside `/devices/:id/probe` (never a modal, B02.1 #2). */
export function TargetEditor({
  initial,
  expectedRevision,
  pending,
  error,
  onSubmit,
  onCancel,
}: {
  initial?: ProbeTarget
  expectedRevision: number
  pending: boolean
  error?: string | null
  onSubmit: (input: ProbeTargetMutationInput) => void
  onCancel: () => void
}) {
  const [label, setLabel] = useState(initial?.label ?? '')
  const [host, setHost] = useState(initial?.host ?? '')
  const [port, setPort] = useState(String(initial?.port ?? 443))
  const [family, setFamily] = useState<ProbeFamily>(initial?.family ?? 'auto')
  const [intervalSec, setIntervalSec] = useState(String(Math.round((initial?.interval_ms ?? 15000) / 1000)))
  const [timeoutMs, setTimeoutMs] = useState(String(initial?.timeout_ms ?? 2000))
  const [enabled, setEnabled] = useState(initial?.enabled ?? true)
  const [fieldError, setFieldError] = useState('')

  const willRetire = Boolean(
    initial && (
      host.trim().toLowerCase() !== initial.host ||
      Number(port) !== initial.port ||
      family !== initial.family ||
      Number(timeoutMs) !== initial.timeout_ms
    ),
  )

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setFieldError('')
    const trimmedLabel = label.trim()
    const trimmedHost = host.trim()
    const portNum = Number(port)
    const intervalMs = Math.round(Number(intervalSec) * 1000)
    const timeoutNum = Number(timeoutMs)

    if (!trimmedLabel || Array.from(trimmedLabel).length > 80) {
      setFieldError('目标别名须为 1–80 个字符。')
      return
    }
    if (!trimmedHost || trimmedHost.includes('://') || trimmedHost.includes('/') || /\s/.test(trimmedHost)) {
      setFieldError('请输入单个域名或 IP 地址，不要携带协议头、端口或路径。')
      return
    }
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
      setFieldError('端口须为 1–65535 的整数。')
      return
    }
    if (!Number.isFinite(intervalMs) || intervalMs < 5000 || intervalMs > 3600000) {
      setFieldError('检测周期须为 5–3600 秒。')
      return
    }
    if (!Number.isInteger(timeoutNum) || timeoutNum < 250 || timeoutNum > 10000 || timeoutNum >= intervalMs) {
      setFieldError('连接超时须为 250–10000 ms 且小于检测周期。')
      return
    }

    onSubmit({
      expected_revision: expectedRevision,
      label: trimmedLabel,
      host: trimmedHost,
      port: portNum,
      family,
      interval_ms: intervalMs,
      timeout_ms: timeoutNum,
      enabled,
    })
  }

  return (
    <form className="target-editor-panel" onSubmit={handleSubmit}>
      <div className="target-editor-header">
        <h3>{initial ? `编辑监测目标：${initial.label}` : '添加监测目标'}</h3>
        <button type="button" className="text-button" disabled={pending} onClick={onCancel}>收起</button>
      </div>
      <div className="target-editor-grid">
        <label>
          目标别名
          <input
            value={label}
            onChange={e => setLabel(e.target.value)}
            placeholder="例如：业务服务"
            maxLength={80}
            required
          />
        </label>
        <label>
          域名或单个 IP
          <input
            value={host}
            onChange={e => setHost(e.target.value)}
            placeholder="service.example"
            spellCheck={false}
            maxLength={253}
            required
          />
        </label>
        <label>
          TCP 端口
          <input
            type="number"
            min={1}
            max={65535}
            value={port}
            onChange={e => setPort(e.target.value)}
            placeholder="443"
            required
          />
        </label>
        <label>
          地址族
          <select value={family} onChange={e => setFamily(e.target.value as ProbeFamily)}>
            <option value="auto">自动（auto）</option>
            <option value="ipv4">仅 IPv4</option>
            <option value="ipv6">仅 IPv6</option>
          </select>
        </label>
        <label>
          检测周期（秒）
          <input
            type="number"
            min={5}
            max={3600}
            value={intervalSec}
            onChange={e => setIntervalSec(e.target.value)}
            required
          />
        </label>
        <label>
          连接超时（ms）
          <input
            type="number"
            min={250}
            max={10000}
            value={timeoutMs}
            onChange={e => setTimeoutMs(e.target.value)}
            required
          />
        </label>
      </div>
      <label className="target-editor-checkbox">
        <input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} />
        <span>保存后立即启用此监测目标</span>
      </label>
      {willRetire && (
        <p className="target-retire-notice" role="status">
          提示：更改地址、端口、地址族或连接超时会退役旧目标 ID 并创建新目标，新旧历史曲线将分开保留，不会混线。
        </p>
      )}
      {(fieldError || error) && <p className="inline-error" role="alert">{fieldError || error}</p>}
      <div className="agent-actions">
        <button type="submit" className="primary-button" disabled={pending}>
          {pending ? '保存中…' : initial ? '保存修改' : '保存目标'}
        </button>
        <button type="button" className="secondary-button" disabled={pending} onClick={onCancel}>取消</button>
      </div>
    </form>
  )
}
