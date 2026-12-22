/**
 * 移植自 shadcn-labs/Pin-UI 原生区块 `HaloSignIn`：旋转点阵光环、错峰去模糊进场、密码显隐与状态滚动按钮，已接入 GhostHand 管理员会话鉴权。
 */
import { useId, useState } from 'react'
import type { FormEvent, SVGProps } from 'react'
import { AnimatePresence, motion, MotionConfig } from 'motion/react'
import type { Transition, Variants } from 'motion/react'
import { useMutation } from '@tanstack/react-query'
import { Hand } from 'lucide-react'
import { api, errorText } from '../../api'
import { CompactThemeToggle } from './ThemeSwitch'
import type { HaloFieldProps, HaloSignInProps, HaloSubmitStatus } from './models'
import './halo-sign-in.css'

const EASE_OUT = [0.16, 1, 0.3, 1] as const
const SPRING: Transition = { type: 'spring', stiffness: 260, damping: 26, mass: 0.9 }

/**
 * 构建子元素错峰进场动画变体。
 */
function createStagger(delayChildren: number, staggerChildren: number): Variants {
  return {
    hidden: {},
    show: { transition: { delayChildren, staggerChildren } },
  }
}

const itemVariants: Variants = {
  hidden: { opacity: 0, y: 14, filter: 'blur(6px)' },
  show: { opacity: 1, y: 0, filter: 'blur(0px)', transition: { duration: 0.7, ease: EASE_OUT } },
}

/**
 * 渲染 Pin-UI 原生 HaloSignIn 风格双主题工作台登录视图。
 */
export function HaloSignIn({ onLogin, theme, onThemeChange, notice }: HaloSignInProps) {
  const [showPassword, setShowPassword] = useState(false)
  const [status, setStatus] = useState<HaloSubmitStatus>('idle')

  const mutation = useMutation({
    mutationFn: ({ username, password }: { username: string; password: string }) =>
      api.login(username, password),
    onSuccess: session => {
      setStatus('done')
      window.setTimeout(() => onLogin(session), 320)
    },
    onError: () => {
      setStatus('idle')
    },
  })

  /**
   * 拦截表单提交并调用 GhostHand 登录接口。
   */
  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (status !== 'idle' || mutation.isPending) return
    const data = new FormData(event.currentTarget)
    setStatus('loading')
    mutation.mutate({
      username: String(data.get('username') ?? ''),
      password: String(data.get('password') ?? ''),
    })
  }

  return (
    <MotionConfig reducedMotion="user">
      <main className="hsi" data-theme={theme}>
        <header className="hsi__topbar">
          <div className="brand">
            <span className="brand-mark">
              <Hand size={18} aria-hidden="true" />
            </span>
            <span>GhostHand</span>
            <span className="pin-version-chip">2.0</span>
          </div>
          <CompactThemeToggle theme={theme} onChange={onThemeChange} />
        </header>

        <motion.section
          aria-labelledby="hsi-title"
          initial={{ opacity: 0, y: 24, scale: 0.97 }}
          animate={{ opacity: 1, y: 0, scale: 1 }}
          transition={{ duration: 0.9, ease: EASE_OUT }}
          className="hsi__tray"
        >
          <motion.div variants={createStagger(0.25, 0.055)} initial="hidden" animate="show" className="hsi__card">
            <HaloMark />

            <motion.header variants={itemVariants} className="hsi__head">
              <h1 id="hsi-title" className="hsi__title">
                登录 GhostHand
              </h1>
              <p className="hsi__lede">使用管理员账号接入并编排你的多端设备</p>
            </motion.header>

            {notice && (
              <motion.div variants={itemVariants} className="hsi__notice" role="status">
                {notice}
              </motion.div>
            )}

            <form onSubmit={handleSubmit} className="hsi__form">
              <motion.div variants={itemVariants}>
                <HaloField
                  type="text"
                  name="username"
                  label="管理员用户名"
                  autoComplete="username"
                  maxLength={64}
                  icon={<UserIcon />}
                />
              </motion.div>

              <motion.div variants={itemVariants}>
                <HaloField
                  type={showPassword ? 'text' : 'password'}
                  name="password"
                  label="登录密码"
                  autoComplete="current-password"
                  icon={<LockIcon />}
                  trailing={
                    <button
                      type="button"
                      onClick={() => setShowPassword(v => !v)}
                      aria-label={showPassword ? '隐藏密码' : '显示密码'}
                      aria-pressed={showPassword}
                      className="hsi__peek"
                    >
                      <AnimatePresence mode="popLayout" initial={false}>
                        <motion.span
                          key={showPassword ? 'off' : 'on'}
                          initial={{ opacity: 0, scale: 0.6, rotate: -20 }}
                          animate={{ opacity: 1, scale: 1, rotate: 0 }}
                          exit={{ opacity: 0, scale: 0.6, rotate: 20 }}
                          transition={{ duration: 0.2 }}
                          className="hsi__peek-icon"
                        >
                          {showPassword ? <EyeOffIcon /> : <EyeIcon />}
                        </motion.span>
                      </AnimatePresence>
                    </button>
                  }
                />
              </motion.div>

              {mutation.isError && (
                <p className="hsi__error" role="alert">
                  {errorText(mutation.error)}
                </p>
              )}

              <motion.div variants={itemVariants} className="hsi__submit-row">
                <motion.button
                  type="submit"
                  whileHover={{ y: -1 }}
                  whileTap={{ scale: 0.985, y: 0 }}
                  transition={SPRING}
                  disabled={status !== 'idle' || mutation.isPending}
                  aria-live="polite"
                  className="hsi__submit"
                >
                  <AnimatePresence mode="popLayout" initial={false}>
                    <motion.span
                      key={status}
                      initial={{ opacity: 0, y: 12 }}
                      animate={{ opacity: 1, y: 0 }}
                      exit={{ opacity: 0, y: -12 }}
                      transition={{ duration: 0.25, ease: EASE_OUT }}
                      className="hsi__submit-label"
                    >
                      {status === 'idle' && '进入工作台'}
                      {status === 'loading' && (
                        <>
                          <SpinnerIcon /> 正在验证身份…
                        </>
                      )}
                      {status === 'done' && '欢迎回来'}
                    </motion.span>
                  </AnimatePresence>
                </motion.button>
              </motion.div>
            </form>
          </motion.div>

          <motion.p
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            transition={{ delay: 0.85, duration: 0.6 }}
            className="hsi__foot"
          >
            GhostHand 2.0 · 自托管多端 AI 控制中心
          </motion.p>
        </motion.section>
      </main>
    </MotionConfig>
  )
}

/**
 * 渲染 HaloSignIn 顶部缓慢旋转的三圈点阵光环与居中徽标。
 */
function HaloMark() {
  const rings = [
    { r: 34, n: 18 },
    { r: 44, n: 24 },
    { r: 54, n: 30 },
  ]
  return (
    <div className="hsi__halo">
      <motion.svg
        viewBox="-60 -60 120 120"
        className="hsi__dots"
        initial={{ opacity: 0, scale: 0.8, rotate: -30 }}
        animate={{ opacity: 1, scale: 1, rotate: 0 }}
        transition={{ duration: 1.4, ease: EASE_OUT, delay: 0.15 }}
        aria-hidden="true"
      >
        <motion.g animate={{ rotate: 360 }} transition={{ duration: 90, ease: 'linear', repeat: Infinity }}>
          {rings.flatMap(({ r, n }, ri) =>
            Array.from({ length: n }, (_, i) => {
              const a = (i / n) * Math.PI * 2 + ri * 0.35
              const cx = Math.round(Math.cos(a) * r * 1000) / 1000
              const cy = Math.round(Math.sin(a) * r * 1000) / 1000
              return <circle key={`${ri}-${i}`} cx={cx} cy={cy} r={0.9} fill="currentColor" />
            }),
          )}
        </motion.g>
      </motion.svg>

      <motion.div
        initial={{ opacity: 0, scale: 0.4, rotate: -12 }}
        animate={{ opacity: 1, scale: 1, rotate: 0 }}
        transition={{ type: 'spring', stiffness: 220, damping: 16, delay: 0.3 }}
        whileHover={{ scale: 1.06, rotate: 4 }}
        className="hsi__mark"
      >
        <Hand size={26} strokeWidth={1.9} aria-hidden="true" />
      </motion.div>
    </div>
  )
}

/**
 * 渲染 HaloSignIn 带图标与聚焦高亮槽的输入字段。
 */
function HaloField({ label, icon, trailing, ...input }: HaloFieldProps) {
  const id = useId()
  return (
    <div className="hsi__field">
      <label htmlFor={id} className="hsi__sr">
        {label}
      </label>
      <span className="hsi__field-icon">{icon}</span>
      <input id={id} required placeholder={label} className="hsi__input" {...input} />
      {trailing && <span className="hsi__trailing">{trailing}</span>}
    </div>
  )
}

/**
 * 渲染用户图标。
 */
function UserIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" {...props}>
      <path d="M12 3a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9ZM5 19.2C5 16.3 8.1 14 12 14s7 2.3 7 5.2a1.8 1.8 0 0 1-1.8 1.8H6.8A1.8 1.8 0 0 1 5 19.2Z" />
    </svg>
  )
}

/**
 * 渲染锁形图标。
 */
function LockIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" {...props}>
      <path
        fillRule="evenodd"
        d="M7 9V7.5a5 5 0 0 1 10 0V9h.5A2.5 2.5 0 0 1 20 11.5v8a2.5 2.5 0 0 1-2.5 2.5h-11A2.5 2.5 0 0 1 4 19.5v-8A2.5 2.5 0 0 1 6.5 9H7Zm2 0h6V7.5a3 3 0 1 0-6 0V9Zm3 4a1.5 1.5 0 0 0-1 2.62V17a1 1 0 1 0 2 0v-1.38A1.5 1.5 0 0 0 12 13Z"
      />
    </svg>
  )
}

/**
 * 渲染显示密码眼睛图标。
 */
function EyeIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" {...props}>
      <path
        fillRule="evenodd"
        d="M12 5c4.6 0 8.3 3.1 9.8 6.4a1.4 1.4 0 0 1 0 1.2C20.3 15.9 16.6 19 12 19s-8.3-3.1-9.8-6.4a1.4 1.4 0 0 1 0-1.2C3.7 8.1 7.4 5 12 5Zm0 3.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7Z"
      />
    </svg>
  )
}

/**
 * 渲染隐藏密码斜杠眼睛图标。
 */
function EyeOffIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" {...props}>
      <path d="M3.3 2.3a1 1 0 0 0-1.4 1.4l2.4 2.4A11.6 11.6 0 0 0 2.2 11.4a1.4 1.4 0 0 0 0 1.2C3.7 15.9 7.4 19 12 19c1.7 0 3.3-.4 4.7-1.2l3 3a1 1 0 0 0 1.4-1.4l-17.8-17.1ZM12 8.5c.2 0 .5 0 .7.1L8.6 4.5A10.9 10.9 0 0 1 12 5c4.6 0 8.3 3.1 9.8 6.4a1.4 1.4 0 0 1 0 1.2 11.7 11.7 0 0 1-2.4 3.4L15.4 12A3.5 3.5 0 0 0 12 8.5Zm-3.4 3.1 3.8 3.8a3.5 3.5 0 0 1-3.8-3.8Z" />
    </svg>
  )
}

/**
 * 渲染按钮加载指示器。
 */
function SpinnerIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox="0 0 24 24" fill="none" aria-hidden="true" className="hsi__spinner" {...props}>
      <circle cx="12" cy="12" r="9" stroke="currentColor" strokeOpacity=".25" strokeWidth="3" />
      <path d="M21 12a9 9 0 0 0-9-9" stroke="currentColor" strokeWidth="3" strokeLinecap="round" />
    </svg>
  )
}
