/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `DynamicDropZone`：保留八层虚线引力环随指针弯曲、黑洞吞噬过渡、上传胶囊与手绘对勾动效，支持点击选择与拖拽上传。
 */
import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { DragEvent } from 'react'
import {
  AnimatePresence,
  motion,
  useAnimate,
  useSpring,
  useTransform,
} from 'motion/react'
import type { MotionValue, TargetAndTransition, Transition } from 'motion/react'
import { cn } from '../../lib/utils'
import { useDocumentTheme } from './useDocumentTheme'
import type { DynamicDropZoneProps, ThemeMode } from './models'
import './dynamic-drop-zone.css'

const W = 380
const H = 196
const RINGS = 8
const PULL_X = 42
const PULL_Y = 26
const COLLAPSE_MS = 320
const DONE_MS = 1400
const PILL_W = 212
const PILL_H = 50
const DEPTH = [0.14, 0.33, 0.5, 0.63, 0.73, 0.8, 0.85, 0.88]

const morph: Transition = { type: 'spring', visualDuration: 0.48, bounce: 0.16 }

const PALETTES: Record<ThemeMode, {
  card: string
  cardClear: string
  cardFade: string
  flash: string
  flashDeep: string
  hole: string
  restShadow: string
  holeShadow: string
  ringFirst: string
  ring: string
  ringAlpha: number
  ringStep: number
  stack: string
  stackAlpha: number
  pill: string
  pillBorder: string
  text: string
}> = {
  light: {
    card: '#ffffff',
    cardClear: 'rgba(255, 255, 255, 0)',
    cardFade: 'rgba(255, 255, 255, 0.72)',
    flash: '#bfbfc2',
    flashDeep: '#3b3b3f',
    hole: '#09090d',
    restShadow:
      'inset 0 0 0 0px rgba(27, 27, 29, 0), inset 0 0 0 0px rgba(58, 58, 62, 0), 0 14px 32px -18px rgba(15, 23, 42, 0.25), 0 0 0 1px rgba(15, 23, 42, 0.08)',
    holeShadow:
      'inset 0 0 0 5px rgba(27, 27, 29, 1), inset 0 0 0 6px rgba(58, 58, 62, 1), 0 24px 56px -18px rgba(0, 0, 20, 0.72), 0 2px 8px rgba(0, 0, 20, 0.35)',
    ringFirst: 'rgba(130, 125, 165, 0.7)',
    ring: '150 152 170',
    ringAlpha: 0.55,
    ringStep: 0.04,
    stack: '150 152 170',
    stackAlpha: 0.52,
    pill: '#ffffff',
    pillBorder: 'rgba(120, 120, 130, 0.7)',
    text: '#52525b',
  },
  dark: {
    card: '#14151c',
    cardClear: 'rgba(20, 21, 28, 0)',
    cardFade: 'rgba(20, 21, 28, 0.72)',
    flash: '#4a4b52',
    flashDeep: '#232428',
    hole: '#000000',
    restShadow:
      'inset 0 0 0 0px rgba(40, 41, 47, 0), inset 0 0 0 0px rgba(70, 72, 82, 0), 0 16px 36px -18px rgba(0, 0, 0, 0.75), 0 0 0 1px rgba(255, 255, 255, 0.08)',
    holeShadow:
      'inset 0 0 0 5px rgba(40, 41, 47, 1), inset 0 0 0 6px rgba(70, 72, 82, 1), 0 24px 60px -18px rgba(99, 102, 241, 0.32), 0 0 0 1px rgba(255, 255, 255, 0.12)',
    ringFirst: 'rgba(170, 170, 215, 0.42)',
    ring: '195 198 220',
    ringAlpha: 0.3,
    ringStep: 0.02,
    stack: '195 198 220',
    stackAlpha: 0.28,
    pill: '#1d1e27',
    pillBorder: 'rgba(195, 198, 220, 0.45)',
    text: '#a1a1aa',
  },
}

/**
 * 计算静止态各层虚线环的位置与圆角。
 */
function idleRect(index: number, radius: number) {
  const inset = 6 + index * 8.5
  return {
    left: inset,
    top: inset,
    width: W - inset * 2,
    height: H - inset * 2,
    borderRadius: Math.max(8, radius - 4 - index * 2),
  }
}

/**
 * 计算拖拽悬停黑洞态各层引力隧道环几何参数。
 */
function tunnelRect(index: number, radius: number, squeeze = 1) {
  const f = DEPTH[index]
  const w = W * (1 - f) * squeeze
  const h = H * (1 - f) * squeeze
  return {
    left: (W - w) / 2,
    top: (H - h) / 2,
    width: w,
    height: h,
    borderRadius: Math.max(6, (radius - 4) * (1 - f) * squeeze + 4),
  }
}

/**
 * 计算上传态最内环变身胶囊、外环抽屉堆叠几何参数。
 */
function stackRect(index: number) {
  const s = RINGS - 1 - index
  const width = PILL_W + s * 18
  return {
    left: (W - width) / 2,
    top: H / 2 - PILL_H / 2 + s * 7,
    width,
    height: s === 0 ? PILL_H : H,
    borderRadius: 13 + s,
  }
}

/**
 * 根据当前阶段构建主卡片背景与阴影动画目标。
 */
function cardTarget(
  phase: 'idle' | 'over' | 'collapse' | 'uploading' | 'done',
  prev: 'idle' | 'over' | 'collapse' | 'uploading' | 'done',
  p: (typeof PALETTES)['light'],
): TargetAndTransition {
  switch (phase) {
    case 'over':
      return {
        scale: 1.04,
        backgroundColor: prev === 'idle' ? [p.card, p.flash, p.flashDeep, p.hole] : p.hole,
        boxShadow: p.holeShadow,
        transition: {
          ...morph,
          backgroundColor: { duration: 0.42, times: [0, 0.3, 0.62, 1], ease: 'easeOut' },
          boxShadow: { duration: 0.32 },
        },
      }
    case 'collapse':
      return {
        scale: 0.96,
        backgroundColor: p.hole,
        boxShadow: p.holeShadow,
        transition: { type: 'spring', visualDuration: 0.3, bounce: 0 },
      }
    case 'uploading':
      return {
        scale: 1,
        backgroundColor: [p.hole, p.flashDeep, p.flash, p.card],
        boxShadow: p.restShadow,
        transition: {
          ...morph,
          backgroundColor: { duration: 0.55, times: [0, 0.28, 0.58, 1], ease: 'easeOut' },
          boxShadow: { duration: 0.35 },
        },
      }
    default:
      return {
        scale: 1,
        backgroundColor: p.card,
        boxShadow: p.restShadow,
        transition: { ...morph, backgroundColor: { duration: 0.3 }, boxShadow: { duration: 0.3 } },
      }
  }
}

/**
 * 渲染单层引力虚线环组件。
 */
function GravityRing({
  index,
  phase,
  flip,
  radius,
  palette,
  mx,
  my,
}: {
  index: number
  phase: 'idle' | 'over' | 'collapse' | 'uploading' | 'done'
  flip: number
  radius: number
  palette: (typeof PALETTES)['light']
  mx: MotionValue<number>
  my: MotionValue<number>
}) {
  const lean = DEPTH[index]
  const x = useTransform(mx, v => v * PULL_X * lean)
  const y = useTransform(my, v => v * PULL_Y * lean)
  const [scope, animateScope] = useAnimate<HTMLDivElement>()

  useEffect(() => {
    if (flip === 0) return
    void animateScope(scope.current, { opacity: [1, 0, 0, 1] }, { duration: 0.55, times: [0, 0.15, 0.35, 1], ease: 'easeOut' })
  }, [flip, animateScope, scope])

  const s = RINGS - 1 - index
  const isPill = s === 0
  let rect = idleRect(index, radius)
  let borderColor = index === 0 ? palette.ringFirst : `rgb(${palette.ring} / ${palette.ringAlpha - index * palette.ringStep})`
  let backgroundColor = palette.cardClear

  if (phase === 'over' || phase === 'collapse') {
    rect = tunnelRect(index, radius, phase === 'collapse' ? 0.82 : 1)
    borderColor = `rgba(255, 255, 255, ${Math.max(0.12, 0.85 - index * 0.11)})`
    backgroundColor = 'rgba(0, 0, 0, 0)'
  } else if (phase === 'uploading' || phase === 'done') {
    rect = stackRect(index)
    borderColor = isPill ? palette.pillBorder : `rgb(${palette.stack} / ${palette.stackAlpha - s * 0.04})`
    backgroundColor = isPill ? palette.pill : palette.card
  }

  const order = phase === 'over' || phase === 'collapse' ? index : s
  const delay = phase === 'uploading' ? 0.16 + order * 0.02 : phase === 'over' ? 0.08 + order * 0.01 : 0.05 + order * 0.018

  return (
    <motion.div
      ref={scope}
      className="pdz__ring"
      style={{ x, y, zIndex: phase === 'uploading' || phase === 'done' ? RINGS - s : index }}
      initial={false}
      animate={{ ...rect, borderColor, backgroundColor }}
      transition={{
        ...morph,
        delay,
        borderColor: { duration: 0.28, delay: phase === 'uploading' ? 0.18 : 0 },
        backgroundColor: { duration: 0.28, delay: phase === 'uploading' ? 0.18 : 0 },
      }}
    />
  )
}

/**
 * 渲染黑洞态随最深层环漂移的提示文本。
 */
function HoleLabel({ mx, my, sinking, text }: { mx: MotionValue<number>; my: MotionValue<number>; sinking: boolean; text: string }) {
  const x = useTransform(mx, v => v * PULL_X * DEPTH[RINGS - 1])
  const y = useTransform(my, v => v * PULL_Y * DEPTH[RINGS - 1])
  return (
    <motion.div style={{ x, y }}>
      <motion.div
        className="pdz__label pdz__label--hole"
        initial={{ opacity: 0, scale: 0.9, filter: 'blur(4px)' }}
        animate={sinking ? { opacity: 0, scale: 0.65, filter: 'blur(4px)' } : { opacity: 1, scale: 1, filter: 'blur(0px)' }}
        exit={{ opacity: 0, scale: 0.7, filter: 'blur(4px)' }}
        transition={{ duration: 0.2 }}
      >
        <span className="pdz__arrow" aria-hidden="true">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round">
            <path d="M12 5v14" />
            <path d="m19 12-7 7-7-7" />
          </svg>
        </span>
        <span>{text}</span>
      </motion.div>
    </motion.div>
  )
}

/**
 * 渲染 Pin-UI 原生 DynamicDropZone 黑洞文件上传区组件。
 */
export function DynamicDropZone({
  onDrop,
  accept,
  multiple = true,
  disabled = false,
  uploading = false,
  uploadPct,
  idleLabel = '拖拽安装包到此处，或点击选择文件',
  overLabel = '松开即可上传',
  uploadingLabel = '正在上传…',
  doneLabel = '上传完成',
  corner = 22,
  theme,
  className,
}: DynamicDropZoneProps) {
  const resolvedTheme = useDocumentTheme(theme)
  const palette = PALETTES[resolvedTheme]
  const radius = Math.min(40, Math.max(8, corner))

  const [phase, setPhaseState] = useState<'idle' | 'over' | 'collapse' | 'uploading' | 'done'>('idle')
  const [flip, setFlip] = useState(0)
  const [scale, setScale] = useState(1)
  const phaseRef = useRef<'idle' | 'over' | 'collapse' | 'uploading' | 'done'>('idle')
  const prevRef = useRef<'idle' | 'over' | 'collapse' | 'uploading' | 'done'>('idle')
  const nativeDepth = useRef(0)
  const wasUploading = useRef(false)
  const cardRef = useRef<HTMLDivElement>(null)
  const fitRef = useRef<HTMLDivElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const timers = useRef<number[]>([])

  const mx = useSpring(0, { stiffness: 220, damping: 22, mass: 0.6 })
  const my = useSpring(0, { stiffness: 220, damping: 22, mass: 0.6 })

  /**
   * 原子切换上传区状态并在明暗切换时触发虚线环闪烁重排。
   */
  function setPhase(next: 'idle' | 'over' | 'collapse' | 'uploading' | 'done') {
    const cur = phaseRef.current
    if (cur === next) return
    prevRef.current = cur
    phaseRef.current = next
    if ((cur === 'idle' && next === 'over') || (cur === 'over' && next === 'idle')) {
      setFlip(n => n + 1)
    }
    setPhaseState(next)
  }

  useLayoutEffect(() => {
    const el = fitRef.current
    if (!el) return
    const fit = () => setScale(Math.min(1, el.clientWidth / W))
    fit()
    const observer = new ResizeObserver(fit)
    observer.observe(el)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    const pending = timers.current
    return () => pending.forEach(clearTimeout)
  }, [])

  useEffect(() => {
    if (uploading) {
      wasUploading.current = true
      setPhase('uploading')
    } else if (wasUploading.current) {
      wasUploading.current = false
      setPhase('done')
      timers.current.forEach(clearTimeout)
      timers.current = [window.setTimeout(() => setPhase('idle'), DONE_MS)]
    }
  }, [uploading])

  /**
   * 追踪指针在卡片内的归一化坐标，驱动引力隧道向指针弯曲。
   */
  function track(clientX: number, clientY: number) {
    const rect = cardRef.current?.getBoundingClientRect()
    if (!rect) return
    mx.set(Math.max(-1, Math.min(1, ((clientX - rect.left) / rect.width) * 2 - 1)))
    my.set(Math.max(-1, Math.min(1, ((clientY - rect.top) / rect.height) * 2 - 1)))
  }

  /**
   * 重置拖拽深度与指针偏移。
   */
  function resetPointer() {
    nativeDepth.current = 0
    mx.set(0)
    my.set(0)
  }

  /**
   * 吞噬文件并触发外部上传回调。
   */
  function submitFiles(files: File[]) {
    if (disabled || files.length === 0) return
    resetPointer()
    timers.current.forEach(clearTimeout)
    setPhase('collapse')
    onDrop(files)
    timers.current = [
      window.setTimeout(() => {
        if (phaseRef.current === 'collapse') setPhase('uploading')
      }, COLLAPSE_MS),
    ]
  }

  const hasFiles = (event: DragEvent) => Array.from(event.dataTransfer.types).includes('Files')
  const canAcceptDrag = !disabled && (phaseRef.current === 'idle' || phaseRef.current === 'over')
  const hole = phase === 'over' || phase === 'collapse'
  const busy = phase === 'uploading' || phase === 'done'

  return (
    <div className={cn('pdz', className)} data-theme={resolvedTheme}>
      <div className="pdz__body">
        <div ref={fitRef} className="pdz__fit" style={{ height: H * scale }}>
          <div className="pdz__scaled" style={{ transform: `scale(${scale})` }}>
            <div className="pdz__zone" style={{ width: W, height: H }}>
              <input
                ref={inputRef}
                type="file"
                accept={accept}
                multiple={multiple}
                hidden
                disabled={disabled}
                onChange={event => {
                  const files = Array.from(event.currentTarget.files ?? [])
                  event.currentTarget.value = ''
                  if (files.length > 0) submitFiles(files)
                }}
              />
              <motion.div
                ref={cardRef}
                role="button"
                tabIndex={disabled ? -1 : 0}
                aria-label={idleLabel}
                aria-busy={busy}
                data-disabled={disabled || undefined}
                onClick={() => {
                  if (!disabled) inputRef.current?.click()
                }}
                onKeyDown={event => {
                  if (!disabled && (event.key === 'Enter' || event.key === ' ')) {
                    event.preventDefault()
                    inputRef.current?.click()
                  }
                }}
                onDragEnter={event => {
                  if (!canAcceptDrag || !hasFiles(event)) return
                  event.preventDefault()
                  nativeDepth.current += 1
                  track(event.clientX, event.clientY)
                  setPhase('over')
                }}
                onDragOver={event => {
                  if (!canAcceptDrag || !hasFiles(event)) return
                  event.preventDefault()
                  event.dataTransfer.dropEffect = 'copy'
                  track(event.clientX, event.clientY)
                }}
                onDragLeave={() => {
                  if (phaseRef.current !== 'over') return
                  nativeDepth.current -= 1
                  if (nativeDepth.current <= 0) {
                    resetPointer()
                    setPhase('idle')
                  }
                }}
                onDrop={event => {
                  event.preventDefault()
                  if (disabled) return
                  const files = Array.from(event.dataTransfer.files)
                  if (files.length > 0) submitFiles(files)
                  else {
                    resetPointer()
                    setPhase('idle')
                  }
                }}
                initial={false}
                animate={cardTarget(phase, prevRef.current, palette)}
                className="pdz__card"
                style={{ borderRadius: radius }}
              >
                <div className="pdz__layer">
                  {Array.from({ length: RINGS }, (_, idx) => (
                    <GravityRing
                      key={idx}
                      index={idx}
                      phase={phase}
                      flip={flip}
                      radius={radius}
                      palette={palette}
                      mx={mx}
                      my={my}
                    />
                  ))}
                </div>

                <motion.div
                  className="pdz__fade"
                  initial={false}
                  animate={{
                    opacity: busy ? 1 : 0,
                    backgroundImage: `linear-gradient(to top, ${palette.card}, ${palette.cardFade}, ${palette.cardClear})`,
                  }}
                  transition={{ duration: 0.28, delay: busy ? 0.2 : 0 }}
                />

                <div className="pdz__layer pdz__labels">
                  <AnimatePresence mode="popLayout" initial={false}>
                    {phase === 'idle' && (
                      <motion.div
                        key="idle"
                        className="pdz__label"
                        initial={{ opacity: 0, scale: 0.92, filter: 'blur(4px)' }}
                        animate={{
                          opacity: 1,
                          scale: 1,
                          filter: 'blur(0px)',
                          color: palette.text,
                          transition: { ...morph, delay: 0.08 },
                        }}
                        exit={{ opacity: 0, scale: 0.9, filter: 'blur(4px)', transition: { duration: 0.12 } }}
                      >
                        <svg className="pdz__clip" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                          <path d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48" />
                        </svg>
                        <span>{idleLabel}</span>
                      </motion.div>
                    )}

                    {hole && <HoleLabel key="hole" mx={mx} my={my} sinking={phase === 'collapse'} text={overLabel} />}

                    {busy && (
                      <motion.div
                        key="busy"
                        className="pdz__label pdz__label--busy"
                        initial={{ opacity: 0, filter: 'blur(6px)', scale: 0.96 }}
                        animate={{ opacity: 1, filter: 'blur(0px)', scale: 1, color: palette.text }}
                        exit={{ opacity: 0, filter: 'blur(4px)', transition: { duration: 0.2 } }}
                      >
                        <span className="pdz__status">
                          {phase === 'uploading' ? (
                            <svg className="pdz__spinner" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2.2} strokeLinecap="round" aria-hidden="true">
                              <circle cx="12" cy="12" r="9" opacity={0.22} />
                              <path d="M21 12a9 9 0 0 0-9-9" />
                            </svg>
                          ) : (
                            <svg className="pdz__icon16" viewBox="0 0 24 24" fill="none" stroke="var(--success, #22c55e)" strokeWidth={2.4} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                              <motion.path
                                d="M5 13l4 4L19 7"
                                initial={{ pathLength: 0 }}
                                animate={{ pathLength: 1 }}
                                transition={{ duration: 0.32, ease: 'easeOut' }}
                              />
                            </svg>
                          )}
                        </span>
                        <span>
                          {phase === 'uploading'
                            ? (uploadPct !== undefined ? `${uploadingLabel} ${uploadPct}%` : uploadingLabel)
                            : doneLabel}
                        </span>
                      </motion.div>
                    )}
                  </AnimatePresence>
                </div>
              </motion.div>
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
