/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `LiquidTabs`：使用 SVG Goo 滤镜融合液态激活页签与主体卡片，支持键盘左右方向键切换与双主题自动同步。
 */
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import type { KeyboardEvent as ReactKeyboardEvent } from 'react'
import { AnimatePresence, LayoutGroup, motion, useReducedMotion } from 'motion/react'
import type { Transition } from 'motion/react'
import { cn } from '../../lib/utils'
import { useDocumentTheme } from './useDocumentTheme'
import type { LiquidTabsProps } from './models'
import './liquid-tabs.css'

const TAB_H = 48
const blobSpring: Transition = { type: 'spring', visualDuration: 0.5, bounce: 0.12 }
const contentSpring: Transition = { type: 'spring', visualDuration: 0.34, bounce: 0 }

/**
 * 渲染 Pin-UI 原生 LiquidTabs 液态文件夹页签容器组件。
 */
export function LiquidTabs<T extends string = string>({
  tabs,
  value,
  onChange,
  children,
  corner = 18,
  theme,
  ariaLabel = '选项卡切换',
  fullWidth = true,
  className,
}: LiquidTabsProps<T>) {
  const resolvedTheme = useDocumentTheme(theme)
  const reduced = useReducedMotion()
  const radius = Math.min(40, Math.max(0, corner))
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, '')
  const gooId = `pltabs-goo-${uid}`

  const [dir, setDir] = useState(1)
  const prevValueRef = useRef<T>(value)
  const rootRef = useRef<HTMLDivElement>(null)
  const tabRefs = useRef<Partial<Record<T, HTMLButtonElement | null>>>({})
  const [blob, setBlob] = useState<{ x: number; w: number } | null>(null)

  /**
   * 测量当前激活页签的位置和宽度，用于驱动液态背景块滑动。
   */
  const measure = useCallback(() => {
    const root = rootRef.current
    const el = tabRefs.current[value]
    if (!root || !el) return
    const r = root.getBoundingClientRect()
    const t = el.getBoundingClientRect()
    setBlob({ x: t.left - r.left, w: t.width })
  }, [value])

  useLayoutEffect(measure, [measure, tabs])

  useEffect(() => {
    const ro = new ResizeObserver(measure)
    if (rootRef.current) ro.observe(rootRef.current)
    Object.values(tabRefs.current).forEach(el => {
      if (el instanceof Element) ro.observe(el)
    })
    document.fonts?.ready.then(measure).catch(() => {})
    return () => ro.disconnect()
  }, [measure, tabs])

  /**
   * 切换激活页签并计算滑动方向。
   */
  function selectTab(next: T) {
    if (next === value) return
    const prevIdx = tabs.findIndex(item => item.value === prevValueRef.current)
    const nextIdx = tabs.findIndex(item => item.value === next)
    setDir(nextIdx >= prevIdx ? 1 : -1)
    prevValueRef.current = next
    onChange(next)
  }

  /**
   * 处理选项卡键盘左右方向键导航。
   */
  function onTabKeyDown(event: ReactKeyboardEvent<HTMLButtonElement>, index: number) {
    if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return
    event.preventDefault()
    const nextIndex = (index + (event.key === 'ArrowRight' ? 1 : -1) + tabs.length) % tabs.length
    const target = tabs[nextIndex]
    if (!target) return
    selectTab(target.value)
    tabRefs.current[target.value]?.focus()
  }

  const activeTab = tabs.find(item => item.value === value)

  return (
    <LayoutGroup id={uid}>
      <div
        ref={rootRef}
        className={cn('pltabs', className)}
        data-theme={resolvedTheme}
        style={fullWidth ? { maxWidth: 'none' } : undefined}
      >
        <svg aria-hidden="true" className="pltabs__defs">
          <defs>
            <filter id={gooId} x="-10%" y="-10%" width="120%" height="120%" colorInterpolationFilters="sRGB">
              <feGaussianBlur in="SourceGraphic" stdDeviation="5" result="blur" />
              <feColorMatrix in="blur" mode="matrix" values="1 0 0 0 0  0 1 0 0 0  0 0 1 0 0  0 0 0 20 -8" />
            </filter>
          </defs>
        </svg>

        <div
          aria-hidden="true"
          className="pltabs__strip"
          style={{ height: TAB_H + radius, borderTopLeftRadius: radius + 4, borderTopRightRadius: radius + 4 }}
        />

        <div aria-hidden="true" className="pltabs__surface">
          <div className="pltabs__gooLayer" style={reduced ? undefined : { filter: `url(#${gooId})` }}>
            <div className="pltabs__body" style={{ top: TAB_H, borderRadius: radius }} />
            {blob && (
              <motion.div
                className="pltabs__blob"
                style={{ height: TAB_H + 16, borderRadius: radius }}
                initial={false}
                animate={{ x: blob.x, width: blob.w }}
                transition={reduced ? { duration: 0.01 } : blobSpring}
              />
            )}
          </div>
        </div>

        <div className="pltabs__bar" style={{ height: TAB_H }}>
          <div role="tablist" aria-label={ariaLabel} className="pltabs__tabs">
            {tabs.map((tab, index) => {
              const isActive = tab.value === value
              return (
                <button
                  key={tab.value}
                  ref={el => {
                    tabRefs.current[tab.value] = el
                  }}
                  type="button"
                  role="tab"
                  aria-selected={isActive}
                  tabIndex={isActive ? 0 : -1}
                  onClick={() => selectTab(tab.value)}
                  onKeyDown={event => onTabKeyDown(event, index)}
                  className="pltabs__tab"
                  data-active={isActive}
                >
                  <span className="pltabs__tabLabel">
                    <span className="pltabs__tabText">
                      {tab.icon}
                      <span>{tab.label}</span>
                    </span>
                  </span>
                  {isActive && (
                    <motion.span
                      layoutId="pltabs-underline"
                      className="pltabs__underline"
                      transition={reduced ? { duration: 0.01 } : blobSpring}
                    />
                  )}
                </button>
              )
            })}
          </div>
        </div>

        <div role="tabpanel" aria-label={activeTab?.label ?? ariaLabel} className="pltabs__panel">
          <AnimatePresence mode="wait" initial={false}>
            <motion.div
              key={value}
              className="pltabs__panelInner"
              initial={reduced ? { opacity: 1 } : { opacity: 0, x: dir * 10 }}
              animate={{ opacity: 1, x: 0 }}
              exit={reduced ? { opacity: 1 } : { opacity: 0, x: dir * -10 }}
              transition={reduced ? { duration: 0.01 } : contentSpring}
            >
              {children}
            </motion.div>
          </AnimatePresence>
        </div>
      </div>
    </LayoutGroup>
  )
}
