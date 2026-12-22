/**
 * Pin-UI 风格分段胶囊选项卡：基于共享 `layoutId` 弹簧滑块实现分组筛选与侧栏分类导航切换。
 */
import { motion, useReducedMotion } from 'motion/react'
import { cn } from '../../lib/utils'
import type { PinPillTabsProps } from './models'

/**
 * 渲染带弹簧滑动高亮胶囊的水平或垂直选项卡组件。
 */
export function PinPillTabs<T extends string = string>({
  items,
  value,
  onChange,
  layoutId,
  ariaLabel,
  orientation = 'horizontal',
  className,
}: PinPillTabsProps<T>) {
  const reduced = useReducedMotion()
  const spring = reduced
    ? { duration: 0.01 }
    : { type: 'spring' as const, stiffness: 460, damping: 34, mass: 0.75 }

  return (
    <div
      className={cn(
        'pin-pill-tabs',
        orientation === 'vertical' && 'is-vertical',
        className,
      )}
      role="tablist"
      aria-label={ariaLabel}
      aria-orientation={orientation}
    >
      {items.map(item => {
        const active = item.value === value
        return (
          <button
            key={item.value}
            type="button"
            role="tab"
            aria-selected={active}
            className={cn('pin-pill-tab', active && 'is-active')}
            onClick={() => onChange(item.value)}
          >
            {active && (
              <motion.span
                layoutId={layoutId}
                className="pin-pill-tab-bg"
                transition={spring}
              />
            )}
            <span className="pin-pill-tab-content">
              {item.icon}
              <span>{item.label}</span>
              {item.badge !== undefined && (
                <span className="pin-pill-tab-badge">{item.badge}</span>
              )}
            </span>
          </button>
        )
      })}
    </div>
  )
}
