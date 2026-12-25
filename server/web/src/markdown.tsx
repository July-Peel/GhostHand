import { isValidElement } from 'react'
import type { ReactNode } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkBreaks from 'remark-breaks'
import remarkGfm from 'remark-gfm'
import { ActionIcon, Anchor, Box, CopyButton, Group, Paper, Table, Text, Tooltip } from '@mantine/core'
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
  let lang = ''
  if (isValidElement<{ className?: string }>(children) && typeof children.props.className === 'string') {
    const match = /language-([A-Za-z0-9_+-]+)/.exec(children.props.className)
    if (match) lang = match[1]
  }
  const code = extractText(children).replace(/\n$/, '')

  return (
    <Paper withBorder radius="sm" my="xs" style={{ overflow: 'hidden' }}>
      <Group
        justify="space-between"
        px="xs"
        py={4}
        style={{ borderBottom: '1px solid var(--mantine-color-default-border)', background: 'var(--mantine-color-default-hover)' }}
      >
        <Text size="xs" c="dimmed" ff="monospace">{lang || 'text'}</Text>
        <CopyButton value={code} timeout={1500}>
          {({ copied, copy }) => (
            <Tooltip label={copied ? '已复制' : '复制'}>
              <ActionIcon variant="subtle" color={copied ? 'teal' : 'gray'} size="xs" onClick={copy} aria-label="复制代码">
                {copied ? <Check size={12} /> : <Copy size={12} />}
              </ActionIcon>
            </Tooltip>
          )}
        </CopyButton>
      </Group>
      <pre>{children}</pre>
    </Paper>
  )
}

export function MarkdownContent({ text }: { text: string }) {
  return (
    <Box className="gh-markdown">
      <ReactMarkdown
        remarkPlugins={[remarkGfm, remarkBreaks]}
        urlTransform={safeUrl}
        components={{
          pre: ({ children }) => <CodeBlock>{children}</CodeBlock>,
          table: ({ children }) => (
            <Table.ScrollContainer minWidth={320} my="xs">
              <Table withTableBorder withColumnBorders striped fz="xs">{children}</Table>
            </Table.ScrollContainer>
          ),
          a: ({ href, children }) => (
            href
              ? <Anchor href={href} target="_blank" rel="noopener noreferrer" size="sm">{children}</Anchor>
              : <span>{children}</span>
          ),
          img: ({ src, alt }) => (
            src && src.startsWith('/api/attachments/')
              ? <img src={src} alt={alt ?? ''} loading="lazy" />
              : src
                ? <Anchor href={src} target="_blank" rel="noopener noreferrer" size="sm">{alt || src}</Anchor>
                : null
          ),
        }}
      >
        {text}
      </ReactMarkdown>
    </Box>
  )
}
