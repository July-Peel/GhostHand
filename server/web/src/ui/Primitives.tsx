import { useEffect, useId, useRef, useState } from 'react'
import type { ButtonHTMLAttributes, InputHTMLAttributes, ReactNode, SelectHTMLAttributes, TextareaHTMLAttributes } from 'react'
import { createPortal } from 'react-dom'
import { AlertCircle, Check, Copy, Eye, EyeOff, Loader2, X } from 'lucide-react'

export function MfSpinner({ size = 16, className = '' }: { size?: number; className?: string }) {
  return <Loader2 size={size} className={`mf-spin ${className}`} style={{ color: 'var(--mf-accent)' }} aria-hidden="true" />
}

export function MfButton({
  variant = 'default',
  size = 'md',
  loading = false,
  leftIcon,
  rightIcon,
  className = '',
  disabled,
  children,
  ...rest
}: ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: 'default' | 'primary' | 'accent' | 'ghost' | 'danger' | 'danger-solid' | 'ok'
  size?: 'xs' | 'sm' | 'md' | 'lg'
  loading?: boolean
  leftIcon?: ReactNode
  rightIcon?: ReactNode
}) {
  const variantCls = variant === 'default' ? '' : variant
  const sizeCls = size === 'md' ? '' : size
  return (
    <button
      type={rest.type ?? 'button'}
      disabled={disabled || loading}
      className={`mf-btn ${variantCls} ${sizeCls} ${className}`.trim()}
      {...rest}
    >
      {loading ? <Loader2 size={14} className="mf-spin" /> : leftIcon}
      {children}
      {!loading && rightIcon}
    </button>
  )
}

export function MfBadge({
  tone = 'muted',
  size = 'md',
  dot = false,
  className = '',
  children,
}: {
  tone?: 'ok' | 'warn' | 'danger' | 'info' | 'muted' | 'primary'
  size?: 'sm' | 'md'
  dot?: boolean
  className?: string
  children: ReactNode
}) {
  return (
    <span className={`mf-badge ${tone} ${size === 'sm' ? 'sm' : ''} ${className}`.trim()}>
      {dot && (
        <span
          className="inline-block w-1.5 h-1.5 rounded-full"
          style={{ background: 'currentColor' }}
        />
      )}
      {children}
    </span>
  )
}

export function MfAlert({
  tone = 'info',
  title,
  icon,
  className = '',
  children,
}: {
  tone?: 'ok' | 'warn' | 'danger' | 'info'
  title?: ReactNode
  icon?: ReactNode
  className?: string
  children?: ReactNode
}) {
  const bg = tone === 'danger'
    ? 'var(--mf-danger-bg)'
    : tone === 'warn'
      ? 'var(--mf-warn-bg)'
      : tone === 'ok'
        ? 'var(--mf-ok-bg)'
        : 'var(--mf-info-bg)'
  const fg = tone === 'danger'
    ? 'var(--mf-danger-fg)'
    : tone === 'warn'
      ? 'var(--mf-warn-fg)'
      : tone === 'ok'
        ? 'var(--mf-ok-fg)'
        : 'var(--mf-info-fg)'
  return (
    <div
      role={tone === 'danger' ? 'alert' : 'status'}
      className={`flex items-start gap-2.5 rounded-[11px] px-3.5 py-2.5 text-[13px] ${className}`.trim()}
      style={{ background: bg, color: fg }}
    >
      <span className="mt-0.5 flex-none">{icon ?? <AlertCircle size={15} />}</span>
      <div className="min-w-0 flex-1">
        {title && <div className="font-semibold mb-0.5">{title}</div>}
        {children}
      </div>
    </div>
  )
}

export function MfField({
  label,
  description,
  error,
  required,
  rightAction,
  htmlFor,
  children,
}: {
  label?: ReactNode
  description?: ReactNode
  error?: ReactNode
  required?: boolean
  rightAction?: ReactNode
  htmlFor?: string
  children: ReactNode
}) {
  return (
    <div className="flex flex-col gap-1.5 min-w-0">
      {(label || rightAction) && (
        <div className="flex items-center justify-between gap-2">
          {label && (
            <label
              htmlFor={htmlFor}
              className="text-[12.5px] font-semibold"
              style={{ color: 'var(--mf-ink)' }}
            >
              {label}
              {required && <span className="ml-0.5" style={{ color: 'var(--mf-danger)' }}>*</span>}
            </label>
          )}
          {rightAction}
        </div>
      )}
      {children}
      {description && !error && (
        <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{description}</div>
      )}
      {error && (
        <div className="text-[12px] font-medium" style={{ color: 'var(--mf-danger-fg)' }}>{error}</div>
      )}
    </div>
  )
}

export function MfInput({
  label,
  description,
  error,
  leftIcon,
  rightSection,
  className = '',
  id,
  ...rest
}: InputHTMLAttributes<HTMLInputElement> & {
  label?: ReactNode
  description?: ReactNode
  error?: ReactNode
  leftIcon?: ReactNode
  rightSection?: ReactNode
}) {
  const autoId = useId()
  const inputId = id ?? autoId
  const inputEl = (
    <div className="relative flex items-center">
      {leftIcon && (
        <span className="pointer-events-none absolute left-3 flex items-center" style={{ color: 'var(--mf-muted)' }}>
          {leftIcon}
        </span>
      )}
      <input
        id={inputId}
        className={`mf-field-input ${error ? 'is-error' : ''} ${leftIcon ? 'pl-9' : ''} ${rightSection ? 'pr-9' : ''} ${className}`.trim()}
        {...rest}
      />
      {rightSection && (
        <span className="absolute right-2 flex items-center">
          {rightSection}
        </span>
      )}
    </div>
  )
  if (!label && !description && !error) return inputEl
  return (
    <MfField label={label} description={description} error={error} required={rest.required} htmlFor={inputId}>
      {inputEl}
    </MfField>
  )
}

export function MfPasswordInput({
  label,
  description,
  error,
  leftIcon,
  className = '',
  id,
  ...rest
}: Omit<InputHTMLAttributes<HTMLInputElement>, 'type'> & {
  label?: ReactNode
  description?: ReactNode
  error?: ReactNode
  leftIcon?: ReactNode
}) {
  const [visible, setVisible] = useState(false)
  const autoId = useId()
  const inputId = id ?? autoId
  return (
    <MfInput
      id={inputId}
      type={visible ? 'text' : 'password'}
      label={label}
      description={description}
      error={error}
      leftIcon={leftIcon}
      className={className}
      rightSection={
        <button
          type="button"
          tabIndex={-1}
          className="mf-icon-btn sm ghost"
          aria-label={visible ? '隐藏密码' : '显示密码'}
          onClick={() => setVisible(v => !v)}
        >
          {visible ? <EyeOff size={15} /> : <Eye size={15} />}
        </button>
      }
      {...rest}
    />
  )
}

export function MfTextarea({
  label,
  description,
  error,
  rightAction,
  className = '',
  id,
  ...rest
}: TextareaHTMLAttributes<HTMLTextAreaElement> & {
  label?: ReactNode
  description?: ReactNode
  error?: ReactNode
  rightAction?: ReactNode
}) {
  const autoId = useId()
  const textareaId = id ?? autoId
  const el = (
    <textarea
      id={textareaId}
      className={`mf-field-textarea ${error ? 'is-error' : ''} ${className}`.trim()}
      {...rest}
    />
  )
  if (!label && !description && !error && !rightAction) return el
  return (
    <MfField label={label} description={description} error={error} rightAction={rightAction} required={rest.required} htmlFor={textareaId}>
      {el}
    </MfField>
  )
}

export function MfSelect({
  label,
  description,
  error,
  options,
  placeholder,
  className = '',
  id,
  ...rest
}: SelectHTMLAttributes<HTMLSelectElement> & {
  label?: ReactNode
  description?: ReactNode
  error?: ReactNode
  placeholder?: string
  options: { value: string; label: string; disabled?: boolean }[]
}) {
  const autoId = useId()
  const selectId = id ?? autoId
  const el = (
    <select
      id={selectId}
      className={`mf-field-select ${error ? 'is-error' : ''} ${className}`.trim()}
      {...rest}
    >
      {placeholder && <option value="">{placeholder}</option>}
      {options.map(opt => (
        <option key={opt.value} value={opt.value} disabled={opt.disabled}>
          {opt.label}
        </option>
      ))}
    </select>
  )
  if (!label && !description && !error) return el
  return (
    <MfField label={label} description={description} error={error} required={rest.required} htmlFor={selectId}>
      {el}
    </MfField>
  )
}

export function MfSwitch({
  checked,
  onChange,
  disabled = false,
  label,
  description,
  ariaLabel,
}: {
  checked: boolean
  onChange: (checked: boolean) => void
  disabled?: boolean
  label?: ReactNode
  description?: ReactNode
  ariaLabel?: string
}) {
  const btn = (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel ?? (typeof label === 'string' ? label : undefined)}
      disabled={disabled}
      className="mf-switch"
      onClick={() => !disabled && onChange(!checked)}
    >
      <span className="mf-switch-knob" />
    </button>
  )
  if (!label && !description) return btn
  return (
    <div className="flex items-center justify-between gap-3">
      <div className="min-w-0">
        {label && <div className="text-[13px] font-medium" style={{ color: 'var(--mf-ink)' }}>{label}</div>}
        {description && <div className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>{description}</div>}
      </div>
      {btn}
    </div>
  )
}

export function MfSegmented<T extends string>({
  value,
  onChange,
  options,
  className = '',
}: {
  value: T
  onChange: (val: T) => void
  options: { value: T; label: ReactNode }[]
  className?: string
}) {
  return (
    <div className={`mf-seg ${className}`.trim()} role="tablist">
      {options.map(opt => (
        <button
          key={opt.value}
          type="button"
          role="tab"
          aria-selected={opt.value === value}
          className={`mf-seg-btn ${opt.value === value ? 'is-active' : ''}`}
          onClick={() => onChange(opt.value)}
        >
          {opt.label}
        </button>
      ))}
    </div>
  )
}

export function MfModal({
  opened,
  onClose,
  title,
  size = 'md',
  children,
}: {
  opened: boolean
  onClose: () => void
  title?: ReactNode
  size?: 'sm' | 'md' | 'lg' | 'xl'
  children: ReactNode
}) {
  useEffect(() => {
    if (!opened) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [opened, onClose])

  if (!opened) return null

  const maxW = size === 'sm' ? '400px' : size === 'lg' ? '680px' : size === 'xl' ? '920px' : '500px'

  return createPortal(
    <div
      className="fixed inset-0 z-[1000] flex items-center justify-center p-4"
      style={{ background: 'rgba(15, 23, 42, 0.45)', backdropFilter: 'blur(4px)' }}
      onMouseDown={e => {
        if (e.target === e.currentTarget) onClose()
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        className="w-full max-h-[90dvh] flex flex-col rounded-[18px] border overflow-hidden"
        style={{
          maxWidth: maxW,
          background: 'var(--mf-card)',
          borderColor: 'var(--mf-border)',
          boxShadow: 'var(--mf-shadow-lg)',
        }}
      >
        {title !== undefined && (
          <div
            className="flex items-center justify-between gap-3 px-5 py-3.5 border-b"
            style={{ borderColor: 'var(--mf-border)' }}
          >
            <div className="text-[15px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>{title}</div>
            <button type="button" className="mf-icon-btn sm ghost" aria-label="关闭" onClick={onClose}>
              <X size={16} />
            </button>
          </div>
        )}
        <div className="p-5 overflow-y-auto min-h-0 flex-1">
          {children}
        </div>
      </div>
    </div>,
    document.body,
  )
}

export function MfCopyButton({
  value,
  label = '复制',
  copiedLabel = '已复制',
  size = 'md',
  variant = 'default',
}: {
  value: string
  label?: string
  copiedLabel?: string
  size?: 'xs' | 'sm' | 'md'
  variant?: 'default' | 'ghost' | 'primary'
}) {
  const [copied, setCopied] = useState(false)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => () => window.clearTimeout(timer.current), [])

  async function doCopy() {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      window.clearTimeout(timer.current)
      timer.current = window.setTimeout(() => setCopied(false), 1800)
    } catch { /* ignore */ }
  }

  return (
    <MfButton
      size={size}
      variant={copied ? 'ok' : variant}
      leftIcon={copied ? <Check size={14} /> : <Copy size={14} />}
      onClick={() => void doCopy()}
    >
      {copied ? copiedLabel : label}
    </MfButton>
  )
}

export function MfProgress({
  value,
  tone = 'accent',
  className = '',
}: {
  value: number
  tone?: 'accent' | 'ok' | 'warn' | 'danger' | 'down'
  className?: string
}) {
  const clamped = Math.max(0, Math.min(100, Number.isFinite(value) ? value : 0))
  return (
    <div className={`mf-bar-track ${className}`.trim()}>
      <div
        className={`mf-bar-fill ${tone === 'accent' ? '' : tone}`}
        style={{ width: `${clamped}%` }}
      />
    </div>
  )
}
