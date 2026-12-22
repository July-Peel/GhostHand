/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `ThemeSwitch`：内置水滴（Droplet）、细雨（Rain）与烟花（Diwali）三种物理切换动效，并提供顶栏紧凑开关。
 */
import { useEffect, useId, useRef, useState } from 'react'
import { createThemeSwitch } from './theme-switch-engine'
import { useDocumentTheme } from './useDocumentTheme'
import type { PinThemeSwitchProps, ThemeEffectName, ThemeSwitchEngine, ThemeSwitchProps } from './models'
import './theme-switch.css'

const EFFECTS: { value: ThemeEffectName; label: string }[] = [
  { value: 'droplet', label: '水滴' },
  { value: 'rain', label: '细雨' },
  { value: 'diwali', label: '烟花' },
]

/**
 * 渲染 Pin-UI 原生 ThemeSwitch 完整互动场景组件（支持水滴/细雨/烟花物理切换）。
 */
export function ThemeSwitch({
  theme,
  onThemeChange,
  defaultEffect = 'droplet',
  onEffectChange,
  sound = true,
  fill = false,
  className,
}: ThemeSwitchProps) {
  const resolvedTheme = useDocumentTheme(theme)
  const rootRef = useRef<HTMLDivElement>(null)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const fxRef = useRef<HTMLDivElement>(null)
  const engineRef = useRef<ThemeSwitchEngine | null>(null)
  const [effect, setEffect] = useState<ThemeEffectName>(defaultEffect)
  const name = useId()

  const effectRef = useRef(effect)
  const soundRef = useRef(sound)
  const onThemeChangeRef = useRef(onThemeChange)
  useEffect(() => {
    effectRef.current = effect
    soundRef.current = sound
    onThemeChangeRef.current = onThemeChange
  }, [effect, sound, onThemeChange])

  useEffect(() => {
    const root = rootRef.current
    const button = buttonRef.current
    const fx = fxRef.current
    if (!root || !button || !fx) return
    const engine = createThemeSwitch({
      root,
      button,
      fx,
      effect: () => effectRef.current,
      sound: () => soundRef.current,
      onCommit: next => onThemeChangeRef.current?.(next),
    })
    engineRef.current = engine
    return () => {
      engine.destroy()
      engineRef.current = null
    }
  }, [])

  useEffect(() => {
    const root = rootRef.current
    if (!root || engineRef.current?.busy()) return
    root.dataset.theme = resolvedTheme
    buttonRef.current?.setAttribute('aria-label', resolvedTheme === 'dark' ? '切换浅色模式' : '切换深色模式')
  }, [resolvedTheme])

  useEffect(() => {
    if (effect !== 'diwali') return
    const run = () => engineRef.current?.prepare()
    if (window.requestIdleCallback) {
      const idle = window.requestIdleCallback(run, { timeout: 1500 })
      return () => window.cancelIdleCallback(idle)
    }
    const timer = window.setTimeout(run, 200)
    return () => window.clearTimeout(timer)
  }, [effect])

  /**
   * 切换主题动效模式。
   */
  function pick(value: ThemeEffectName) {
    setEffect(value)
    onEffectChange?.(value)
  }

  return (
    <div
      ref={rootRef}
      className={className ? `pts ${className}` : 'pts'}
      data-theme={resolvedTheme}
      data-effect={effect}
      data-fill={fill || undefined}
    >
      <div className="pts__stage">
        <button
          ref={buttonRef}
          type="button"
          className="pts__toggle"
          aria-label={resolvedTheme === 'dark' ? '切换浅色模式' : '切换深色模式'}
        >
          <ThemeIcons />
        </button>

        <fieldset className="pts__effects" data-pts-target="">
          <legend className="pts__sr">主题切换特效</legend>
          <span className="pts__thumb" aria-hidden="true" />
          {EFFECTS.map(option => (
            <label key={option.value} className="pts__option">
              <input
                type="radio"
                name={name}
                value={option.value}
                checked={effect === option.value}
                onChange={() => pick(option.value)}
              />
              <span>{option.label}</span>
            </label>
          ))}
        </fieldset>
      </div>
      <div ref={fxRef} className="pts__fx" aria-hidden="true" />
    </div>
  )
}

/**
 * 渲染顶栏使用的 Pin-UI 紧凑型原生主题切换按钮（复用 `.pts__toggle` 与日月旋转图标动效）。
 */
export function CompactThemeToggle({ theme, onChange, className }: PinThemeSwitchProps) {
  return (
    <span className={className ? `pts-compact ${className}` : 'pts-compact'} data-theme={theme}>
      <button
        type="button"
        className="pts__toggle"
        aria-label={theme === 'dark' ? '切换浅色模式' : '切换深色模式'}
        title={theme === 'dark' ? '切换浅色模式' : '切换深色模式'}
        onClick={() => onChange(theme === 'dark' ? 'light' : 'dark')}
      >
        <ThemeIcons />
      </button>
    </span>
  )
}

/**
 * 渲染 Pin-UI ThemeSwitch 原生日月双态 SVG 图标。
 */
function ThemeIcons() {
  return (
    <>
      <svg className="pts__icon pts__icon--moon" width="22" height="22" viewBox="0 0 24 24" fill="none" aria-hidden="true">
        <path
          d="M20.985 12.486C20.8913 14.2221 20.2967 15.894 19.2731 17.2994C18.2495 18.7048 16.8407 19.7837 15.217 20.4055C13.5934 21.0274 11.8243 21.1656 10.1238 20.8035C8.42322 20.4414 6.86395 19.5945 5.63446 18.3652C4.40497 17.1358 3.55789 15.5766 3.19562 13.8761C2.83334 12.1756 2.97139 10.4065 3.59308 8.78282C4.21476 7.15909 5.29346 5.75019 6.69877 4.72644C8.10409 3.70268 9.77586 3.1079 11.512 3.014C11.917 2.992 12.129 3.474 11.914 3.817C11.1949 4.96755 10.887 6.32787 11.0405 7.67595C11.1949 9.02403 11.7999 10.2803 12.7593 11.2397C13.7187 12.1991 14.975 12.805 16.323 12.9585C17.6711 13.112 19.0314 12.8041 20.182 12.085C20.526 11.87 21.007 12.081 20.985 12.486Z"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
      <svg className="pts__icon pts__icon--sun" width="22" height="22" viewBox="0 0 24 24" fill="none" aria-hidden="true">
        <g stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <circle cx="12" cy="12" r="4" />
          <path d="M12 2V4M12 20V22M4.93 4.93L6.34 6.34M17.66 17.66L19.07 19.07M2 12H4M20 12H22M6.34 17.66L4.93 19.07M19.07 4.93L17.66 6.34" />
        </g>
      </svg>
    </>
  )
}
