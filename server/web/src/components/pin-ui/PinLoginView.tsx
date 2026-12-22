/**
 * Pin-UI Blocx 风格双主题工作台登录视图：磨砂卡片、环境光晕网格背景与物理按钮反馈。
 */
import type { FormEvent } from 'react'
import { useMutation } from '@tanstack/react-query'
import { motion, useReducedMotion } from 'motion/react'
import { ArrowRight, Hand, LoaderCircle, ShieldCheck } from 'lucide-react'
import { api, errorText } from '../../api'
import { PinThemeSwitch } from './PinThemeSwitch'
import type { PinLoginViewProps } from './models'

/**
 * 渲染 GhostHand 2.0 的 Pin-UI 双主题管理员登录页面。
 */
export function PinLoginView({ onLogin, theme, onThemeChange, notice }: PinLoginViewProps) {
  const reduced = useReducedMotion()
  const mutation = useMutation({
    mutationFn: ({ username, password }: { username: string; password: string }) =>
      api.login(username, password),
    onSuccess: onLogin,
  })

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const fields = new FormData(event.currentTarget)
    mutation.mutate({
      username: String(fields.get('username')),
      password: String(fields.get('password')),
    })
  }

  return (
    <div className="pin-login-page">
      <div className="pin-login-mesh" aria-hidden="true" />
      <div className="pin-login-grid" aria-hidden="true" />

      <header className="pin-login-topbar">
        <div className="brand">
          <span className="brand-mark">
            <Hand size={18} aria-hidden="true" />
          </span>
          <span className="brand-title">GhostHand</span>
          <span className="pin-version-chip">2.0</span>
        </div>
        <PinThemeSwitch theme={theme} onChange={onThemeChange} />
      </header>

      <main className="pin-login-main">
        <motion.form
          className="pin-login-card"
          onSubmit={submit}
          initial={reduced ? false : { opacity: 0, y: 18, scale: 0.98 }}
          animate={{ opacity: 1, y: 0, scale: 1 }}
          transition={
            reduced
              ? { duration: 0.01 }
              : { type: 'spring', stiffness: 360, damping: 28 }
          }
        >
          <div className="pin-login-badge">
            <ShieldCheck size={14} aria-hidden="true" />
            <span>自托管多端 AI 控制中心</span>
          </div>

          <div className="pin-login-heading">
            <h1>登录工作台</h1>
            <p>使用管理员账号安全连接并编排你的 Windows、Linux 与 Android 设备。</p>
          </div>

          {notice && (
            <div className="login-notice" role="status">
              {notice}
            </div>
          )}

          <div className="pin-field-group">
            <label htmlFor="username">用户名</label>
            <input
              id="username"
              name="username"
              autoComplete="username"
              placeholder="输入管理员用户名"
              maxLength={64}
              required
            />
          </div>

          <div className="pin-field-group">
            <label htmlFor="password">密码</label>
            <input
              id="password"
              name="password"
              type="password"
              autoComplete="current-password"
              placeholder="输入登录密码"
              required
            />
          </div>

          {mutation.isError && (
            <p className="inline-error" role="alert">
              {errorText(mutation.error)}
            </p>
          )}

          <motion.button
            className="primary-button pin-login-submit"
            type="submit"
            disabled={mutation.isPending}
            whileHover={reduced ? undefined : { y: -1 }}
            whileTap={reduced ? undefined : { scale: 0.985 }}
          >
            <span>{mutation.isPending ? '正在验证身份…' : '进入工作台'}</span>
            {mutation.isPending ? (
              <LoaderCircle size={16} className="spin" />
            ) : (
              <ArrowRight size={16} />
            )}
          </motion.button>
        </motion.form>
      </main>
    </div>
  )
}
