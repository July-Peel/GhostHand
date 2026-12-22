/**
 * Pin-UI 风格路由切页过渡容器：替代旧版水滴动画，提供统一的轻量弹簧渐显与位移收束动效。
 */
import { AnimatePresence, motion, useReducedMotion } from 'motion/react'
import { cn } from '../../lib/utils'
import type { PinPageTransitionProps } from './models'

/**
 * 渲染路由切换时的轻量 Pin-UI 弹簧切页动画容器。
 */
export function PinPageTransition({ routeKey, children, className }: PinPageTransitionProps) {
  const reduced = useReducedMotion()

  return (
    <AnimatePresence mode="wait" initial={false}>
      <motion.div
        key={routeKey}
        className={cn('pin-page-stage', className)}
        initial={reduced ? { opacity: 1 } : { opacity: 0, y: 8 }}
        animate={{ opacity: 1, y: 0 }}
        exit={reduced ? { opacity: 1 } : { opacity: 0, y: -4 }}
        transition={
          reduced
            ? { duration: 0.01 }
            : { type: 'spring', stiffness: 420, damping: 34, mass: 0.72 }
        }
      >
        {children}
      </motion.div>
    </AnimatePresence>
  )
}
