import { isValidElement, useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkBreaks from 'remark-breaks'
import remarkGfm from 'remark-gfm'
import { Check, Copy } from 'lucide-react'

function safeUrl(value: string): string {
  const trimmed = value.trim()
  if (!trimmed) return ''
  if (trimmed.startsWith('/api/attachments/')) return trimmed
  try {
    const parsed = new URL(trimmed, window.location.origin)
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:' || parsed.protocol === 'mailto:') {
      return trimmed
    }
  } catch {
    return ''
  }
  return ''
}

function extractText(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(extractText).join('')
  if (isValidElement<{ children?: ReactNode }>(node)) return extractText(node.props.children)
  return ''
}

function CodeBlock({ children }: { children: ReactNode }) {
  const [copied, setCopied] = useState(false)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => () => window.clearTimeout(timer.current), [])

  let lang = ''
  if (isValidElement<{ className?: string }>(children) && typeof children.props.className === 'string') {
    const match = /language-([A-Za-z0-9_+-]+)/.exec(children.props.className)
    if (match) lang = match[1]
  }
  const code = extractText(children).replace(/\n$/, '')

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(code)
      setCopied(true)
      window.clearTimeout(timer.current)
      timer.current = window.setTimeout(() => setCopied(false), 1500)
    } catch { /* ignore */ }
  }

  return (
    <div
      className="my-2 overflow-hidden rounded-[10px] border"
      style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card)' }}
    >
      <div
        className="flex items-center justify-between px-3 py-1 border-b"
        style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
      >
        <span
          className="text-[11.5px]"
          style={{ color: 'var(--mf-muted)', fontFamily: 'var(--mf-mono)' }}
        >
          {lang || 'text'}
        </span>
        <button
          type="button"
          className="mf-icon-btn sm ghost"
          title={copied ? '已复制' : '复制'}
          aria-label="复制代码"
          onClick={() => void handleCopy()}
          style={copied ? { color: 'var(--mf-ok-fg)' } : undefined}
        >
          {copied ? <Check size={12} /> : <Copy size={12} />}
        </button>
      </div>
      <pre>{children}</pre>
    </div>
  )
}

export function MarkdownContent({ text }: { text: string }) {
  return (
    <div className="gh-markdown">
      <ReactMarkdown
        remarkPlugins={[remarkGfm, remarkBreaks]}
        urlTransform={safeUrl}
        components={{
          pre: ({ children }) => <CodeBlock>{children}</CodeBlock>,
          table: ({ children }) => (
            <div className="my-2 overflow-x-auto rounded-[10px] border" style={{ borderColor: 'var(--mf-border)' }}>
              <table className="mf-table text-[12px] min-w-[320px]">{children}</table>
            </div>
          ),
          a: ({ href, children }) => (
            href
              ? (
                <a
                  href={href}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="text-[13.5px] underline underline-offset-2 hover:opacity-80"
                  style={{ color: 'var(--mf-accent)' }}
                >
                  {children}
                </a>
              )
              : <span>{children}</span>
          ),
          img: ({ src, alt }) => (
            src && src.startsWith('/api/attachments/')
              ? <img src={src} alt={alt ?? ''} loading="lazy" />
              : src
                ? (
                  <a
                    href={src}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="text-[13.5px] underline underline-offset-2 hover:opacity-80"
                    style={{ color: 'var(--mf-accent)' }}
                  >
                    {alt || src}
                  </a>
                )
                : null
          ),
        }}
      >
        {text}
      </ReactMarkdown>
    </div>
  )
}
