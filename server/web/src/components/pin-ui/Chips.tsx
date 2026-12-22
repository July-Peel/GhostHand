/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `Chips`：保留 3D 凸起按压行程（`--lift`）、弹簧回弹物理反馈与轻量合成触感音效，支持受控筛选与瞬时快捷指令。
 */
import { useCallback, useEffect, useRef } from 'react'
import type { CSSProperties, KeyboardEvent, PointerEvent } from 'react'
import { animate, useReducedMotion } from 'motion/react'
import { cn } from '../../lib/utils'
import { useDocumentTheme } from './useDocumentTheme'
import type { PinChipsProps } from './models'
import './chips.css'

const SOFT = { type: 'spring', stiffness: 420, damping: 30, mass: 0.7 } as const
const SNAP = { type: 'spring', stiffness: 900, damping: 26, mass: 0.5 } as const
const POP = { type: 'spring', stiffness: 700, damping: 18, mass: 0.6 } as const
const DOWN = 1

/**
 * 合成轻量塑料触感按压音效（不依赖外部音频文件）。
 */
function useChipSound(enabled: boolean) {
  const ctxRef = useRef<AudioContext | null>(null)

  useEffect(() => () => void ctxRef.current?.close().catch(() => {}), [])

  return useCallback((pitch: number, dur: number) => {
    if (!enabled || typeof window === 'undefined') return
    try {
      const AC = window.AudioContext ?? (window as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
      if (!AC) return
      if (!ctxRef.current) ctxRef.current = new AC()
      const ctx = ctxRef.current
      if (ctx.state === 'suspended') void ctx.resume()
      const t0 = ctx.currentTime
      const osc = ctx.createOscillator()
      const gain = ctx.createGain()
      osc.type = 'triangle'
      osc.frequency.setValueAtTime(pitch, t0)
      osc.frequency.exponentialRampToValueAtTime(Math.max(40, pitch * 0.45), t0 + dur)
      gain.gain.setValueAtTime(0.0001, t0)
      gain.gain.exponentialRampToValueAtTime(0.05, t0 + 0.004)
      gain.gain.exponentialRampToValueAtTime(0.0001, t0 + dur)
      osc.connect(gain).connect(ctx.destination)
      osc.start(t0)
      osc.stop(t0 + dur + 0.02)
    } catch {
      // 忽略浏览器音频自动播放策略限制。
    }
  }, [enabled])
}

/**
 * 渲染 Pin-UI 原生 3D 物理触感 Chips 芯片组组件。
 */
export function PinChips<T extends string = string>({
  items,
  value = null,
  onSelect,
  ariaLabel,
  corner = 11,
  shadow = 42,
  compact = true,
  sound = false,
  theme,
  className,
}: PinChipsProps<T>) {
  const resolvedTheme = useDocumentTheme(theme)
  const reduced = useReducedMotion()
  const chipRefs = useRef(new Map<T, HTMLButtonElement>())
  const playTone = useChipSound(sound)
  const restLift = compact ? 3 : 4

  /**
   * 同步单个芯片的按压深度与垂直位移。
   */
  const setDepth = useCallback(
    (el: HTMLButtonElement, lift: number, transition: typeof SOFT | typeof SNAP | typeof POP = SNAP) => {
      const y = restLift - lift
      if (reduced) {
        el.style.setProperty('--lift', `${lift}px`)
        el.style.transform = `translateY(${y}px)`
        return
      }
      el.style.setProperty('--lift', `${lift}px`)
      animate(el, { y }, transition)
    },
    [reduced, restLift],
  )

  useEffect(() => {
    chipRefs.current.forEach((el, id) => {
      const selected = value !== null && id === value
      setDepth(el, selected ? DOWN : restLift, SOFT)
    })
  }, [value, items, restLift, setDepth])

  /**
   * 处理芯片按下物理下沉反馈。
   */
  function handlePointerDown(event: PointerEvent<HTMLButtonElement>, id: T, disabled?: boolean) {
    if (disabled || event.button !== 0) return
    const el = chipRefs.current.get(id)
    if (!el) return
    playTone(220, 0.045)
    setDepth(el, DOWN, SNAP)
    if (!reduced) animate(el, { scale: 0.975 }, SNAP)
  }

  /**
   * 处理芯片抬起弹性复位。
   */
  function handlePointerRelease(id: T) {
    const el = chipRefs.current.get(id)
    if (!el) return
    const selected = value !== null && id === value
    if (!selected) {
      setDepth(el, restLift, POP)
    }
    if (!reduced) animate(el, { scale: 1 }, SOFT)
  }

  /**
   * 支持左右方向键在芯片之间切换焦点。
   */
  function handleKeyDown(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const step = event.key === 'ArrowRight' || event.key === 'ArrowDown'
      ? 1
      : event.key === 'ArrowLeft' || event.key === 'ArrowUp'
        ? -1
        : 0
    if (!step) return
    event.preventDefault()
    const target = items[(index + step + items.length) % items.length]
    if (target) chipRefs.current.get(target.id)?.focus()
  }

  const v = Math.min(100, Math.max(0, shadow)) / 100
  const style = {
    '--corner': `${Math.min(28, Math.max(6, corner))}px`,
    '--shade': (v * 1.4).toFixed(3),
    '--cast': (0.04 + v * 0.45).toFixed(3),
  } as CSSProperties

  return (
    <div className={cn('pchips', compact && 'pchips--compact', className)} data-theme={resolvedTheme} style={style}>
      <div className="pchips__list" role={value !== null ? 'listbox' : 'group'} aria-label={ariaLabel}>
        {items.map((item, idx) => {
          const selected = value !== null && item.id === value
          return (
            <button
              key={item.id}
              ref={node => {
                if (node) chipRefs.current.set(item.id, node)
                else chipRefs.current.delete(item.id)
              }}
              type="button"
              role={value !== null ? 'option' : undefined}
              aria-selected={value !== null ? selected : undefined}
              data-selected={selected}
              disabled={item.disabled}
              className="pchips__chip"
              onPointerDown={event => handlePointerDown(event, item.id, item.disabled)}
              onPointerUp={() => handlePointerRelease(item.id)}
              onPointerCancel={() => handlePointerRelease(item.id)}
              onPointerLeave={() => handlePointerRelease(item.id)}
              onClick={() => {
                if (item.disabled) return
                playTone(320, 0.055)
                onSelect(item.id)
              }}
              onKeyDown={event => handleKeyDown(event, idx)}
            >
              {item.icon && <span className="pchips__icon" aria-hidden="true">{item.icon}</span>}
              <span className="pchips__label">{item.label}</span>
            </button>
          )
        })}
      </div>
    </div>
  )
}
