/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `PromptComposer`：保留花瓣模式胶囊、圆角输入槽与弹簧发送按钮，承接 GhostHand 聊天输入、@引用、/指令与拖拽传图。
 */
import { motion, useReducedMotion } from 'motion/react'
import { ArrowUp, LoaderCircle } from 'lucide-react'
import { useDocumentTheme } from './useDocumentTheme'
import type { PromptComposerProps } from './models'
import './prompt-composer.css'

/**
 * 渲染 Pin-UI PromptComposer 花瓣徽标 SVG。
 */
function PetalsIcon() {
  return (
    <svg className="pcmp__petals" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <circle cx="8" cy="3.2" r="2.1" />
      <circle cx="12.5" cy="6.6" r="2.1" />
      <circle cx="10.8" cy="11.9" r="2.1" />
      <circle cx="5.2" cy="11.9" r="2.1" />
      <circle cx="3.5" cy="6.6" r="2.1" />
    </svg>
  )
}

/**
 * 渲染 Pin-UI 原生 PromptComposer 对话输入容器组件。
 */
export function PromptComposer({
  onSubmit,
  badgeLabel,
  quickCommandsSlot,
  errorSlot,
  popoverSlot,
  attachmentsSlot,
  inputSlot,
  leadingToolsSlot,
  canSend,
  sending = false,
  dragging = false,
  onDragOver,
  onDragLeave,
  onDrop,
  hint = 'Enter 发送 · Shift + Enter 换行',
  theme,
}: PromptComposerProps) {
  const resolvedTheme = useDocumentTheme(theme)
  const reduced = useReducedMotion()

  return (
    <form className="composer" aria-label="发送消息" onSubmit={onSubmit}>
      <div className="pcmp" data-theme={resolvedTheme}>
        {quickCommandsSlot}
        {errorSlot}

        <div
          className={'pcmp__field' + (dragging ? ' is-dragging' : '')}
          onDragOver={onDragOver}
          onDragLeave={onDragLeave}
          onDrop={onDrop}
        >
          {popoverSlot}
          {attachmentsSlot}

          <div className="pcmp__controls">
            {inputSlot}
            <div className="pcmp__barFoot">
              <div className="pcmp__leftTools">
                {leadingToolsSlot}
                <span className="pcmp__pill" title={badgeLabel}>
                  <PetalsIcon />
                  <span>{badgeLabel}</span>
                </span>
              </div>

              <motion.button
                type="submit"
                className="pcmp__send"
                aria-label="发送消息"
                data-ready={canSend}
                disabled={!canSend || sending}
                whileHover={!reduced && canSend && !sending ? { scale: 1.06 } : undefined}
                whileTap={!reduced && canSend && !sending ? { scale: 0.94 } : undefined}
              >
                {sending ? <LoaderCircle size={16} className="spin" /> : <ArrowUp size={17} strokeWidth={2.4} />}
              </motion.button>
            </div>
          </div>
        </div>

        {hint && <p className="pcmp__hint">{hint}</p>}
      </div>
    </form>
  )
}
