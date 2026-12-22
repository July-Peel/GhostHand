/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `SelectionList`：保留磁性吸合色块、撞击回弹与 `clip-path` 擦拭上色动效，支持受控路由同步与键盘导航。
 */
import { useEffect, useRef } from 'react'
import type { KeyboardEvent as ReactKeyboardEvent } from 'react'
import { animate, stagger, useReducedMotion } from 'motion/react'
import type { AnimationPlaybackControls } from 'motion/react'
import { cn } from '../../lib/utils'
import { useDocumentTheme } from './useDocumentTheme'
import type { SelectionListProps } from './models'
import './selection-list.css'

const GAP = 4
const PULL = (GAP + 1) / 2
const RECOIL = 0.5
const SNAP = 0.32
const CONTACT = SNAP * 0.55
const TEASE = 0.75

/**
 * 渲染 Pin-UI 原生 SelectionList 磁性单选列表组件。
 */
export function SelectionList<T extends string = string>({
  items,
  value,
  onChange,
  label,
  theme,
  compact = false,
  className,
}: SelectionListProps<T>) {
  const resolvedTheme = useDocumentTheme(theme)
  const reduced = useReducedMotion() ?? false
  const rowEls = useRef<(HTMLButtonElement | null)[]>([])
  const rows = useRef<{ on: boolean; fillAnim: AnimationPlaybackControls | null; clip: { l: number; r: number } }[]>([])
  const idleText = resolvedTheme === 'dark' ? '#f4f4f5' : '#111111'

  /**
   * 依据是否开启减弱动态偏好返回动画配置。
   */
  function timing<Opts extends object>(opts: Opts) {
    return reduced ? { duration: 0 } : opts
  }

  /**
   * 查询指定行内部的动画子元素节点。
   */
  function parts(index: number) {
    const row = rowEls.current[index]
    if (!row) return null
    const swatch = row.querySelector<HTMLElement>('.psel__swatch')
    const dot = row.querySelector<HTMLElement>('.psel__dot')
    const labelEl = row.querySelector<HTMLElement>('.psel__label')
    const fill = row.querySelector<HTMLElement>('.psel__fill')
    const text = row.querySelector<HTMLElement>('.psel__text')
    if (!swatch || !dot || !labelEl || !fill || !text) return null
    return { row, swatch, dot, label: labelEl, fill, text }
  }

  /**
   * 驱动单行执行磁性吸合或释放弹簧动画。
   */
  function animateRow(index: number, on: boolean) {
    const state = (rows.current[index] ??= { on: false, fillAnim: null, clip: { l: 0, r: 100 } })
    const el = parts(index)
    const item = items[index]
    if (!el || !item) return
    if (state.on === on) {
      if (!on) el.text.style.color = idleText
      return
    }
    state.on = on

    const snapT = timing({
      duration: SNAP,
      times: [0, 0.55, 0.75, 1],
      ease: [
        [0.55, 0, 1, 0.45],
        [0.22, 1, 0.36, 1],
        [0.45, 0, 0.55, 1],
      ] as [number, number, number, number][],
    })
    const releaseT = timing({ type: 'spring' as const, stiffness: 520, damping: 19, delay: 0.1 })
    const colorT = timing({ duration: 0.24, ease: [0.22, 1, 0.36, 1] as const })
    const popT = timing({ type: 'spring' as const, stiffness: 600, damping: 18 })
    const fillT = timing({ duration: 0.36, ease: [0.32, 0.72, 0, 1] as const })

    if (on) {
      animate(el.swatch, { x: [null, PULL, PULL - RECOIL, PULL] }, snapT)
      animate(el.label, { x: [null, -PULL, -PULL + RECOIL, -PULL] }, snapT)
    } else {
      animate(el.swatch, { x: 0 }, releaseT)
      animate(el.label, { x: 0 }, releaseT)
    }

    const lead = on && !reduced ? CONTACT : 0
    if (on && state.clip.l >= 100) state.clip = { l: 0, r: 100 }
    const from = { ...state.clip }
    const to = on ? { l: 0, r: 0 } : { l: 100, r: 0 }
    state.fillAnim?.stop()
    state.fillAnim = animate(0, 1, {
      ...fillT,
      delay: lead,
      onUpdate: p => {
        state.clip = { l: from.l + (to.l - from.l) * p, r: from.r + (to.r - from.r) * p }
        el.fill.style.clipPath = `inset(0% ${state.clip.r}% 0% ${state.clip.l}%)`
      },
    })

    animate(el.text, { color: on ? item.activeText : idleText }, { ...colorT, delay: lead })
    animate(el.swatch, { backgroundColor: on ? item.dark : item.accent }, { ...colorT, delay: lead })
    animate(el.dot, { backgroundColor: on ? item.accent : item.dark }, { ...colorT, delay: lead })
    animate(el.dot, { scale: on ? [0.35, 1] : [0.75, 1] }, on ? { ...popT, delay: lead } : popT)
  }

  useEffect(() => {
    const selectedIndex = items.findIndex(item => item.value === value)
    items.forEach((_, idx) => animateRow(idx, idx === selectedIndex))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [value, idleText, items.length])

  useEffect(() => {
    const els = rowEls.current.filter((r): r is HTMLButtonElement => Boolean(r))
    if (els.length === 0) return
    const swatches = els.map(r => r.querySelector<HTMLElement>('.psel__swatch')).filter((s): s is HTMLElement => Boolean(s))
    const delay = stagger(0.045, { startDelay: 0.04 })
    const a = animate(els, { opacity: [0, 1], x: [-12, 0] }, timing({ type: 'spring' as const, stiffness: 320, damping: 26, delay }))
    const b = swatches.length > 0
      ? animate(swatches, { scale: [0.5, 1] }, timing({ type: 'spring' as const, stiffness: 420, damping: 20, delay }))
      : null
    return () => {
      a.stop()
      b?.stop()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const softT = timing({ type: 'spring' as const, stiffness: 500, damping: 32 })
  const popT = timing({ type: 'spring' as const, stiffness: 600, damping: 18 })
  const teaseT = timing({ type: 'spring' as const, stiffness: 380, damping: 24 })

  /**
   * 悬停时让未选中行的色块与标签微距靠近。
   */
  function onEnter(index: number) {
    const el = parts(index)
    if (!el) return
    animate(el.row, { x: 2 }, softT)
    if (!rows.current[index]?.on) {
      animate(el.dot, { scale: 1.2 }, popT)
      animate(el.swatch, { x: TEASE }, teaseT)
      animate(el.label, { x: -TEASE }, teaseT)
      el.label.classList.add('psel__label--hover')
    }
  }

  /**
   * 离开时恢复未选中行的默认间距。
   */
  function onLeave(index: number) {
    const el = parts(index)
    if (!el) return
    animate(el.row, { x: 0, scale: 1 }, softT)
    animate(el.dot, { scale: 1 }, popT)
    if (!rows.current[index]?.on) {
      animate(el.swatch, { x: 0 }, teaseT)
      animate(el.label, { x: 0 }, teaseT)
    }
    el.label.classList.remove('psel__label--hover')
  }

  /**
   * 支持方向键、Home 与 End 在列表间切换焦点。
   */
  function onKeyDown(event: ReactKeyboardEvent<HTMLButtonElement>, index: number) {
    const n = items.length
    const step = ({ ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 } as Record<string, number>)[event.key]
    if (step) {
      event.preventDefault()
      rowEls.current[(index + step + n) % n]?.focus()
    } else if (event.key === 'Home') {
      event.preventDefault()
      rowEls.current[0]?.focus()
    } else if (event.key === 'End') {
      event.preventDefault()
      rowEls.current[n - 1]?.focus()
    }
  }

  return (
    <div className={cn('psel', compact && 'psel--compact', className)} data-theme={resolvedTheme}>
      <div className="psel__list" role="tablist" aria-label={label} aria-orientation="vertical">
        {items.map((item, idx) => {
          const active = item.value === value
          return (
            <button
              key={item.value}
              ref={el => {
                rowEls.current[idx] = el
              }}
              type="button"
              role="tab"
              className="psel__row"
              aria-selected={active}
              onClick={() => onChange(item.value)}
              onPointerEnter={() => onEnter(idx)}
              onPointerLeave={() => onLeave(idx)}
              onPointerDown={() => {
                const row = rowEls.current[idx]
                if (row) animate(row, { scale: 0.975 }, softT)
              }}
              onPointerUp={() => {
                const row = rowEls.current[idx]
                if (row) animate(row, { scale: 1 }, softT)
              }}
              onKeyDown={event => onKeyDown(event, idx)}
            >
              <span className="psel__swatch" style={{ background: item.accent }}>
                <span className="psel__dot" style={{ background: item.dark }} />
              </span>
              <span className="psel__label">
                <span className="psel__fill" style={{ background: item.accent }} />
                <span className="psel__text" style={{ color: idleText }}>
                  {item.label}
                </span>
              </span>
            </button>
          )
        })}
      </div>
    </div>
  )
}
