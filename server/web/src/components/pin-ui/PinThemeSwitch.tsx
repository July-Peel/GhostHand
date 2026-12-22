/**
 * Pin-UI 风格双主题胶囊切换开关：以物理弹簧滑块与日/月图标旋转过渡实现浅色与深色模式无缝切换。
 */
import { motion, useReducedMotion } from 'motion/react'
import { Moon, Sun } from 'lucide-react'
import { cn } from '../../lib/utils'
import type { PinThemeSwitchProps } from './models'

/**
 * 渲染支持浅色 / 深色双态的 Pin-UI 弹簧胶囊切换控件。
 */
export function PinThemeSwitch({ theme, onChange, className }: PinThemeSwitchProps) {
  const reduced = useReducedMotion()
  const spring = reduced
    ? { duration: 0.01 }
    : { type: 'spring' as const, stiffness: 520, damping: 34, mass: 0.7 }

  return (
    <div
      className={cn('pin-theme-switch', className)}
      role="group"
      aria-label="界面主题切换"
    >
      <button
        type="button"
        className={cn('pin-theme-option', theme === 'light' && 'is-active')}
        aria-pressed={theme === 'light'}
        aria-label="切换浅色模式"
        title="浅色模式"
        onClick={() => onChange('light')}
      >
        {theme === 'light' && (
          <motion.span
            layoutId="pin-theme-indicator"
            className="pin-theme-indicator"
            transition={spring}
          />
        )}
        <motion.span
          className="pin-theme-glyph"
          animate={reduced ? undefined : { rotate: theme === 'light' ? 0 : -28, scale: theme === 'light' ? 1 : 0.9 }}
          transition={spring}
        >
          <Sun size={14} aria-hidden="true" />
        </motion.span>
      </button>

      <button
        type="button"
        className={cn('pin-theme-option', theme === 'dark' && 'is-active')}
        aria-pressed={theme === 'dark'}
        aria-label="切换深色模式"
        title="深色模式"
        onClick={() => onChange('dark')}
      >
        {theme === 'dark' && (
          <motion.span
            layoutId="pin-theme-indicator"
            className="pin-theme-indicator"
            transition={spring}
          />
        )}
        <motion.span
          className="pin-theme-glyph"
          animate={reduced ? undefined : { rotate: theme === 'dark' ? 0 : 28, scale: theme === 'dark' ? 1 : 0.9 }}
          transition={spring}
        >
          <Moon size={14} aria-hidden="true" />
        </motion.span>
      </button>
    </div>
  )
}
