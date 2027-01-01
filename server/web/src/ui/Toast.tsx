import { useEffect, useState } from 'react'
import { AlertCircle, CheckCircle2, Info, X } from 'lucide-react'

export type ToastTone = 'teal' | 'green' | 'red' | 'yellow' | 'orange' | 'blue' | 'gray' | 'info'

export type ToastItem = {
  id: number
  title?: string
  message: string
  color?: ToastTone | string
}

type Listener = (items: ToastItem[]) => void

let seq = 1
let queue: ToastItem[] = []
const listeners = new Set<Listener>()

function emit() {
  for (const fn of listeners) fn([...queue])
}

export const notifications = {
  show(opts: { title?: string; message: string; color?: string; autoClose?: number | false }) {
    const id = seq++
    queue = [...queue.slice(-4), { id, title: opts.title, message: opts.message, color: opts.color }]
    emit()
    const ms = opts.autoClose === false ? 0 : (typeof opts.autoClose === 'number' ? opts.autoClose : 3500)
    if (ms > 0) {
      window.setTimeout(() => {
        queue = queue.filter(item => item.id !== id)
        emit()
      }, ms)
    }
    return String(id)
  },
  dismiss(id: number) {
    queue = queue.filter(item => item.id !== id)
    emit()
  },
}

export function ToastViewport() {
  const [items, setItems] = useState<ToastItem[]>([])

  useEffect(() => {
    listeners.add(setItems)
    return () => { listeners.delete(setItems) }
  }, [])

  if (items.length === 0) return null

  return (
    <div
      className="fixed top-4 right-4 z-[9999] flex flex-col gap-2 max-w-[360px] w-[calc(100vw-32px)] pointer-events-none"
      aria-live="polite"
    >
      {items.map(item => {
        const tone = item.color === 'red'
          ? 'danger'
          : item.color === 'yellow' || item.color === 'orange'
            ? 'warn'
            : item.color === 'teal' || item.color === 'green'
              ? 'ok'
              : 'info'
        return (
          <div
            key={item.id}
            className="pointer-events-auto flex items-start gap-2.5 rounded-[13px] border px-3.5 py-2.5 shadow-lg"
            style={{
              background: 'var(--mf-card)',
              borderColor: 'var(--mf-border)',
              boxShadow: 'var(--mf-shadow-lg)',
            }}
          >
            <span
              className="mt-0.5 flex-none"
              style={{
                color: tone === 'danger'
                  ? 'var(--mf-danger-fg)'
                  : tone === 'warn'
                    ? 'var(--mf-warn-fg)'
                    : tone === 'ok'
                      ? 'var(--mf-ok-fg)'
                      : 'var(--mf-info-fg)',
              }}
            >
              {tone === 'danger' ? <AlertCircle size={16} /> : tone === 'ok' ? <CheckCircle2 size={16} /> : <Info size={16} />}
            </span>
            <div className="min-w-0 flex-1 text-[13px]">
              {item.title && <div className="font-semibold" style={{ color: 'var(--mf-ink)' }}>{item.title}</div>}
              <div style={{ color: item.title ? 'var(--mf-muted)' : 'var(--mf-ink)' }}>{item.message}</div>
            </div>
            <button
              type="button"
              className="mf-icon-btn sm ghost"
              aria-label="关闭通知"
              onClick={() => notifications.dismiss(item.id)}
            >
              <X size={14} />
            </button>
          </div>
        )
      })}
    </div>
  )
}
