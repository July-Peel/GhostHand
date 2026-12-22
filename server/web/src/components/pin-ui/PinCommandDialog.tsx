/**
 * Pin-UI 风格玻璃态命令面板弹窗：用于 `Ctrl+K` 全局设备与页面快速跳转。
 */
import { useEffect } from 'react'
import { AnimatePresence, motion, useReducedMotion } from 'motion/react'
import { X } from 'lucide-react'
import type { PinCommandDialogProps } from './models'

/**
 * 渲染带高斯模糊遮罩与弹簧缩放动效的 Pin-UI 命令面板。
 */
export function PinCommandDialog({
  open,
  onClose,
  title = '快速跳转',
  children,
}: PinCommandDialogProps) {
  const reduced = useReducedMotion()

  useEffect(() => {
    if (!open) return
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === 'Escape') {
        event.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open, onClose])

  return (
    <AnimatePresence>
      {open && (
        <motion.div
          className="pin-command-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={title}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: reduced ? 0.01 : 0.16 }}
          onClick={event => {
            if (event.target === event.currentTarget) onClose()
          }}
        >
          <motion.div
            className="pin-command-dialog"
            initial={reduced ? { opacity: 1 } : { opacity: 0, scale: 0.96, y: -12 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={reduced ? { opacity: 1 } : { opacity: 0, scale: 0.97, y: -6 }}
            transition={
              reduced
                ? { duration: 0.01 }
                : { type: 'spring', stiffness: 460, damping: 32, mass: 0.72 }
            }
          >
            <div className="pin-command-header">
              <span>{title}</span>
              <button
                type="button"
                className="icon-button pin-command-close"
                aria-label="关闭命令面板"
                onClick={onClose}
              >
                <X size={15} />
              </button>
            </div>
            <div className="pin-command-body">{children}</div>
            <div className="pin-command-footer">
              <span><kbd>↑</kbd><kbd>↓</kbd> 导航</span>
              <span><kbd>Enter</kbd> 进入</span>
              <span><kbd>Esc</kbd> 关闭</span>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  )
}
