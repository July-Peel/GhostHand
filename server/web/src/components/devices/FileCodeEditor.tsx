import { useCallback, useMemo, useState } from 'react'
import type { Dispatch, SetStateAction } from 'react'
import { Alert, Group, Paper, Select, Text, useComputedColorScheme } from '@mantine/core'
import { AlertCircle, Info } from 'lucide-react'
import { useQuery } from '@tanstack/react-query'
import CodeMirror from '@uiw/react-codemirror'
import type { BasicSetupOptions } from '@uiw/react-codemirror'
import { deleteCharBackwardStrict, insertNewline, insertTab, invertedEffects } from '@codemirror/commands'
import { LanguageDescription } from '@codemirror/language'
import { languages } from '@codemirror/language-data'
import { EditorState, Prec, StateEffect, StateField } from '@codemirror/state'
import { EditorView, keymap } from '@codemirror/view'
import type { ViewUpdate } from '@codemirror/view'
import { breakCode } from '../../services/files'
import type { TextDocument } from '../../services/files'

const plain = '纯文本'
const compose = 'Docker Compose (YAML)'
const choices = [plain, compose, ...new Set(languages.map(item => item.name).sort())]
const setup: BasicSetupOptions = {
  indentOnInput: false,
  closeBrackets: false,
  closeBracketsKeymap: false,
  autocompletion: false,
  completionKeymap: false,
}
const editing = [
  EditorState.tabSize.of(4),
  EditorView.contentAttributes.of({ 'aria-label': '文件内容', spellcheck: 'false', autocorrect: 'off', autocapitalize: 'off' }),
  Prec.highest(keymap.of([
    { key: 'Enter', run: insertNewline, shift: insertNewline },
    { key: 'Backspace', run: deleteCharBackwardStrict },
    { key: 'Tab', run: insertTab },
  ])),
]

function languageFor(path: string) {
  const name = path.split('/').at(-1)!
  const lower = name.toLowerCase()
  // Compose files use the official YAML grammar, including override files.
  if (/^(docker-)?compose(?:\..+)?\.ya?ml$/.test(lower) || lower === 'docker-compose') return compose
  if (/^dockerfile(?:\..+)?$/i.test(name)) return 'Dockerfile'
  if (/^\.env(?:\..+)?$/.test(lower)) return 'Properties files'
  if (/^(\.(bashrc|zshrc|profile|bash_profile)|.+\.zsh)$/.test(lower)) return 'Shell'
  return (LanguageDescription.matchFilename(languages, name) ??
    LanguageDescription.matchFilename(languages, lower))?.name ?? plain
}

// Track only mixed line endings. Undo and redo carry separator metadata
// alongside CodeMirror's own document changes, including grouped edits.
function mixedEndings(initial: string, eol: string) {
  const restore = StateEffect.define<string>()
  const field = StateField.define<string>({
    create: () => initial,
    update(previous, tr) {
      for (let i = tr.effects.length - 1; i >= 0; i--) {
        const effect = tr.effects[i]
        if (effect.is(restore)) return effect.value
      }
      if (!tr.docChanged) return previous
      const parts: string[] = []
      let cursor = 0
      tr.changes.iterChanges((from, to, _newFrom, _newTo, inserted) => {
        const start = tr.startState.doc.lineAt(from).number - 1
        const end = tr.startState.doc.lineAt(to).number - 1
        const count = inserted.lines - 1
        if (count === end - start) return
        parts.push(previous.slice(cursor, start), previous.slice(start, Math.min(end, start + count)))
        if (count > end - start) parts.push(breakCode(eol).repeat(count - (end - start)))
        cursor = end
      })
      return parts.length ? parts.join('') + previous.slice(cursor) : previous
    },
  })
  const history = invertedEffects.of(tr => tr.docChanged ? [restore.of(tr.startState.field(field))] : [])
  return { field, history }
}

type Props = {
  doc: TextDocument
  setDoc: Dispatch<SetStateAction<TextDocument | null>>
  readOnly: boolean
}

export default function FileCodeEditor({ doc, setDoc, readOnly }: Props) {
  const theme = useComputedColorScheme('light', { getInitialValueInEffect: true })
  const [language, setLanguage] = useState(() => languageFor(doc.path))
  const grammarName = language === compose ? 'YAML' : language
  const description = languages.find(item => item.name === grammarName)
  const grammar = useQuery({
    queryKey: ['file-editor-language', grammarName],
    queryFn: () => description!.load(),
    enabled: !!description,
    staleTime: Infinity,
    retry: false,
  })
  const endings = useMemo(() => doc.originalBreaks === null ? null : mixedEndings(doc.originalBreaks, doc.eol),
    [doc.originalBreaks, doc.eol])
  const extensions = useMemo(() => [
    editing,
    ...(endings ? [endings.field, endings.history] : []),
    // Use the parser alone. Language-specific editing helpers can insert
    // extra HTML tags or Markdown list markers.
    ...(grammar.data ? [grammar.data.language] : []),
  ], [endings, grammar.data])
  const change = useCallback((text: string, update: ViewUpdate) => {
    const breaks = endings ? update.state.field(endings.field) : null
    setDoc(current => current && { ...current, text, breaks })
  }, [endings, setDoc])

  const eolValue = doc.breaks !== null ? 'mixed' : doc.eol === '\r\n' ? 'crlf' : doc.eol === '\r' ? 'cr' : 'lf'
  const eolData = useMemo(() => {
    const base = [
      { value: 'lf', label: 'LF (Unix)' },
      { value: 'crlf', label: 'CRLF (Windows)' },
      { value: 'cr', label: 'CR' },
    ]
    return doc.breaks !== null ? [{ value: 'mixed', label: '混合换行' }, ...base] : base
  }, [doc.breaks])

  function changeEol(value: string | null) {
    if (!value || value === 'mixed') return
    const nextEol = value === 'crlf' ? '\r\n' : value === 'cr' ? '\r' : '\n'
    setDoc(current => current && { ...current, eol: nextEol, breaks: null })
  }

  return <>
    <Group gap="xs" wrap="wrap">
      <Text size="xs" c="dimmed" truncate="start" flex={1} miw={140} title={doc.path}>{doc.path}</Text>
      <Group gap="xs" wrap="nowrap">
        <Select size="xs" w={144} aria-label="换行符格式" allowDeselect={false}
          data={eolData} value={eolValue} onChange={changeEol} disabled={readOnly} />
        <Select size="xs" w={196} aria-label="语法高亮语言" searchable allowDeselect={false}
          data={choices} value={language} onChange={value => setLanguage(value ?? plain)}
          disabled={readOnly} nothingFoundMessage="未找到语言" />
      </Group>
    </Group>
    {doc.encoding === 'gb18030' && (
      <Alert variant="light" color="blue" py={6} px="sm" icon={<Info size={15} />}>
        <Text size="xs">检测到原文件为 GBK/GB18030 编码，保存时将统一转换为 UTF-8。</Text>
      </Alert>
    )}
    {grammar.isError && (
      <Alert variant="light" color="orange" py={6} px="sm" icon={<AlertCircle size={15} />}>
        <Text size="xs">语言包加载失败，仍可按纯文本编辑和保存。</Text>
      </Alert>
    )}
    <Paper withBorder radius="sm" style={{ overflow: 'hidden' }}>
      <CodeMirror value={doc.text} onChange={change} extensions={extensions} theme={theme}
        height="58vh" basicSetup={setup} indentWithTab={false} readOnly={readOnly} editable={!readOnly}
        autoFocus />
    </Paper>
  </>
}
