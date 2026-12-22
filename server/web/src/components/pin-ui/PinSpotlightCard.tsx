/**
 * Pin-UI 风格聚光灯交互卡片：支持光标追踪微光边框、弹簧入场与悬停轻抬物理反馈。
 */
import { useCallback, useRef } from 'react'
import type { MouseEvent } from 'react'
import { motion, useReducedMotion } from 'motion/react'
import { cn } from '../../lib/utils'
import type { PinSpotlightCardProps } from './models'

/**
 * 渲染具备光标聚光灯质感与弹簧微抬交互的设备/内容卡片容器。
 */
export function PinSpotlightCard({
  children,
  className,
  dataDeviceCard,
  focused,
  index = 0,
}: PinSpotlightCardProps) {
  const cardRef = useRef<HTMLElement>(null)
  const reduced = useReducedMotion()

  const handleMouseMove = useCallback((event: MouseEvent<HTMLElement>) => {
    if (reduced) return
    const node = cardRef.current
    if (!node) return
    const rect = node.getBoundingClientRect()
    node.style.setProperty('--pin-spot-x', `${event.clientX - rect.left}px`)
    node.style.setProperty('--pin-spot-y', `${event.clientY - rect.top}px`)
  }, [reduced])

  return (
    <motion.article
      ref={cardRef}
      data-device-card={dataDeviceCard}
      onMouseMove={handleMouseMove}
      initial={reduced ? false : { opacity: 0, y: 10 }}
      animate={{ opacity: 1, y: 0 }}
      transition={
        reduced
          ? { duration: 0.01 }
          : {
              type: 'spring',
              stiffness: 380,
              damping: 30,
              delay: Math.min(index * 0.035, 0.24),
            }
      }
      whileHover={reduced ? undefined : { y: -2 }}
      className={cn('pin-spotlight-card', focused && 'is-focused', className)}
    >
      <div className="pin-spotlight-halo" aria-hidden="true" />
      <div className="pin-spotlight-inner">{children}</div>
    </motion.article>
  )
}
