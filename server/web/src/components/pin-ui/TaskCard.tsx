/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `TaskCard`：具备像素对齐 SVG 连接树、弹簧勾选动效、进度胶囊与语义状态标签，已接入 GhostHand 聊天任务卡片。
 */
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { animate, motion, useReducedMotion } from 'motion/react'
import type { Transition } from 'motion/react'
import { Activity, ChevronDown } from 'lucide-react'
import { cn } from '../../lib/utils'
import { useDocumentTheme } from './useDocumentTheme'
import type { PinTaskCardProps } from './models'
import './task-card.css'

const SPRING: Transition = { type: 'spring', stiffness: 500, damping: 36 }
const SOFT: Transition = { type: 'spring', stiffness: 260, damping: 30 }
const EASE_OUT = [0.22, 1, 0.36, 1] as const

const CHECK = { size: 16, view: 20, r: 8.9, stroke: 1.4 }
const ROW = { x: 18, pad: 2, h: 32 }
const FILL_R = 9.6
const RING_EDGE = ROW.x + ROW.pad + CHECK.size / 2 - (CHECK.r + CHECK.stroke / 2) * (CHECK.size / CHECK.view)
const TREE = { top: 6, radius: 7, reach: RING_EDGE + 0.5 }

/**
 * 构建对齐设备像素栅格的 SVG 任务树干与分支路径。
 */
function buildTreePaths(count: number, dpr: number) {
  if (count <= 0) return null
  const snap = (value: number) => (Math.round(value * dpr) + 0.5) / dpr
  const w = Math.max(1, Math.round(1.2 * dpr)) / dpr
  const x = snap(1)
  const ys = Array.from({ length: count }, (_, idx) => snap(TREE.top + idx * ROW.h + ROW.h / 2))
  const lastY = ys[ys.length - 1]
  const r = TREE.radius
  const trunk = `M ${x} 0 L ${x} ${lastY - r} Q ${x} ${lastY} ${x + r} ${lastY} L ${TREE.reach} ${lastY}`
  const branches = ys.slice(0, -1).map(y => `M ${x} ${y - r} Q ${x} ${y} ${x + r} ${y} L ${TREE.reach} ${y}`)
  return { trunk, branches, w }
}

/**
 * 渲染 Pin-UI TaskCard 弹簧填充与对勾描绘动画圆环。
 */
function StepCheck({ done, reduced }: { done: boolean; reduced: boolean | null }) {
  return (
    <svg viewBox={`0 0 ${CHECK.view} ${CHECK.view}`} width={CHECK.size} height={CHECK.size} className="ptask__check" aria-hidden="true">
      <circle className="ptask__ring" cx="10" cy="10" r={CHECK.r} fill="none" strokeWidth={CHECK.stroke} />
      <motion.circle
        className="ptask__fill"
        cx="10"
        cy="10"
        initial={false}
        animate={{ r: done ? FILL_R : 0 }}
        transition={reduced ? { duration: 0 } : done ? SPRING : { duration: 0.16, ease: 'easeIn' }}
      />
      <motion.path
        className="ptask__tick"
        d="M6.3 10.2l2.45 2.45 5-5.1"
        fill="none"
        strokeWidth="1.9"
        strokeLinecap="round"
        strokeLinejoin="round"
        initial={false}
        animate={{ pathLength: done ? 1 : 0 }}
        transition={reduced ? { duration: 0 } : done ? { duration: 0.24, ease: 'easeOut' } : { duration: 0.12 }}
      />
    </svg>
  )
}

/**
 * 渲染 Pin-UI 原生 TaskCard 任务进度卡片组件。
 */
export function PinTaskCard({
  title,
  subtitle,
  statusLabel,
  statusTone,
  stepDone,
  stepTotal,
  progressNote,
  elapsedText,
  steps,
  defaultStepsOpen = false,
  actions,
  alerts,
  theme,
  className,
}: PinTaskCardProps) {
  const resolvedTheme = useDocumentTheme(theme)
  const reduced = useReducedMotion()
  const uid = useId()
  const [expanded, setExpanded] = useState(defaultStepsOpen)
  useEffect(() => {
    if (defaultStepsOpen) setExpanded(true)
  }, [defaultStepsOpen])
  const [dpr, setDpr] = useState(1)
  const pctRef = useRef<HTMLSpanElement>(null)
  const prevPct = useRef(0)

  const safeTotal = Math.max(0, stepTotal)
  const safeDone = Math.max(0, Math.min(stepDone, safeTotal || stepDone))
  const pct = safeTotal > 0 ? Math.round((safeDone / safeTotal) * 100) : statusTone === 'green' ? 100 : 0
  const allDone = statusTone === 'green' || (safeTotal > 0 && safeDone >= safeTotal)

  useLayoutEffect(() => {
    setDpr(window.devicePixelRatio || 1)
  }, [])

  useEffect(() => {
    const el = pctRef.current
    if (!el) return
    if (reduced) {
      el.textContent = String(pct)
      prevPct.current = pct
      return
    }
    const ctrl = animate(prevPct.current, pct, {
      duration: 0.35,
      ease: EASE_OUT,
      onUpdate: val => {
        el.textContent = String(Math.round(val))
      },
    })
    prevPct.current = pct
    return () => ctrl.stop()
  }, [pct, reduced])

  const tree = expanded ? buildTreePaths(steps.length, dpr) : null

  return (
    <div className={cn('ptask', className)} data-theme={resolvedTheme}>
      <motion.article
        className="ptask__card"
        aria-label={title}
        initial={reduced ? false : { opacity: 0, y: 6 }}
        animate={{ opacity: 1, y: 0 }}
        transition={reduced ? { duration: 0 } : SOFT}
      >
        <header className="ptask__head">
          <div className="ptask__brand">
            <span className="ptask__logo" aria-hidden="true">
              <Activity size={16} />
            </span>
            <div className="ptask__titleWrap">
              <h2 className="ptask__title">{title}</h2>
              {subtitle && <p className="ptask__subtitle">{subtitle}</p>}
            </div>
          </div>

          <span className="ptask__pill" data-tone={statusTone} role="status">
            <span className="ptask__dot" aria-hidden="true" />
            <span>{statusLabel}</span>
          </span>
        </header>

        <div className="ptask__progressRow">
          <div
            className="ptask__progress"
            role="progressbar"
            aria-label="任务进度"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={pct}
          >
            <svg
              viewBox="0 0 24 24"
              className="ptask__progressIcon"
              data-done={allDone || undefined}
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <circle cx="12" cy="12" r="9.2" />
              <path d="m8.4 12.3 2.5 2.5 4.8-5" />
            </svg>
            <span className="ptask__count">
              {safeDone}/{safeTotal}
            </span>
            <span className="ptask__track">
              <motion.span
                className="ptask__bar"
                initial={false}
                animate={{ width: `${pct}%` }}
                transition={reduced ? { duration: 0 } : SOFT}
              />
            </span>
            <span className="ptask__pct">
              <span ref={pctRef}>{pct}</span>%
            </span>
          </div>
          {elapsedText && <span className="ptask__elapsed">{elapsedText}</span>}
        </div>

        {progressNote && <p className="ptask__note">{progressNote}</p>}

        {steps.length > 0 && (
          <div>
            <button
              type="button"
              className="ptask__treeToggle"
              aria-expanded={expanded}
              onClick={() => setExpanded(open => !open)}
            >
              <span>步骤记录（{steps.length}）</span>
              <ChevronDown
                size={14}
                style={{
                  transform: expanded ? 'rotate(180deg)' : 'rotate(0deg)',
                  transition: 'transform 180ms ease',
                }}
              />
            </button>

            {expanded && (
              <ul className="ptask__tasks" aria-label="步骤记录">
                <svg
                  className="ptask__tree"
                  width={TREE.reach}
                  height={TREE.top + ROW.h * steps.length}
                  aria-hidden="true"
                >
                  {tree && (
                    <>
                      <motion.path
                        className="ptask__line"
                        d={tree.trunk}
                        strokeWidth={tree.w}
                        initial={reduced ? false : { pathLength: 0 }}
                        animate={{ pathLength: 1 }}
                        transition={{ duration: 0.42, ease: EASE_OUT }}
                      />
                      {tree.branches.map((d, idx) => (
                        <motion.path
                          key={idx}
                          className="ptask__line"
                          d={d}
                          strokeWidth={tree.w}
                          initial={reduced ? false : { pathLength: 0 }}
                          animate={{ pathLength: 1 }}
                          transition={{ duration: 0.22, ease: EASE_OUT, delay: 0.08 + idx * 0.04 }}
                        />
                      ))}
                    </>
                  )}
                </svg>
                {steps.map(step => (
                  <li key={`${uid}-${step.key}`} className="ptask__task">
                    <div className="ptask__row" style={{ left: ROW.x, paddingLeft: ROW.pad }}>
                      <span className="ptask__rowMain">
                        <StepCheck done={step.done} reduced={reduced} />
                        <span className="ptask__label" title={step.label}>{step.label}</span>
                      </span>
                      {step.meta && <time className="ptask__meta">{step.meta}</time>}
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}

        {actions && <footer className="ptask__footer">{actions}</footer>}
        {alerts && <div className="ptask__alerts">{alerts}</div>}
      </motion.article>
    </div>
  )
}
