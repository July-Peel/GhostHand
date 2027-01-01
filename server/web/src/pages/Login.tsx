import { useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation } from '@tanstack/react-query'
import { AlertCircle, ArrowRight, CheckCircle2, Lock } from 'lucide-react'
import { NewPasswordFields, validateNewPassword } from '../security'
import { api, ApiError, errorText } from '../api'
import type { Session } from '../api'
import { Brand, ColorSchemeToggle } from '../main'
import { useMaofanTheme } from '../theme'
import { MfButton, MfPasswordInput } from '../ui/Primitives'

export function LoginPage({
  onLogin,
  notice,
}: {
  onLogin: (session: Session) => void
  notice?: string
}) {
  const { loginGradient, runtime } = useMaofanTheme()
  const [upgrade, setUpgrade] = useState(false)
  const [next, setNext] = useState('')
  const [confirm, setConfirm] = useState('')
  const [error, setError] = useState('')
  const [password, setPassword] = useState('')
  const [remember, setRemember] = useState(true)

  const mutation = useMutation({
    mutationFn: () => api.login(password, upgrade ? next : undefined, remember),
    gcTime: 0,
    onError: problem => {
      if (problem instanceof ApiError && problem.status === 409) {
        setUpgrade(true)
      } else {
        setError(errorText(problem))
      }
    },
    onSuccess: session => onLogin(session),
  })

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (mutation.isPending || !password) return
    const issue = upgrade ? validateNewPassword(next, confirm) : ''
    setError(issue)
    if (issue) return
    mutation.mutate()
  }

  return (
    <div className="mf-login-body" data-gradient={loginGradient}>
      <div className="mf-login-bg" aria-hidden="true">
        <div className="mf-login-gradient" />
        <div className="mf-login-orb orb-1" />
        <div className="mf-login-orb orb-2" />
      </div>

      <main className="mf-login-stage">
        <section className="mf-login-card">
          <div className="flex items-start justify-between gap-3 mb-6">
            <div className="flex flex-col gap-1 min-w-0">
              <Brand />
              <span className="text-[12.5px] font-medium" style={{ color: 'var(--mf-muted)' }}>
                {upgrade ? '原密码需要升级，完成后将重置旧会话' : 'AI 远程设备控制与探针工作台'}
              </span>
            </div>
            <ColorSchemeToggle />
          </div>

          {notice && (
            <div
              className="flex items-center gap-2 rounded-[11px] px-3 py-2.5 mb-4 text-[12.5px] font-medium"
              style={{ background: 'var(--mf-ok-bg)', color: 'var(--mf-ok-fg)' }}
            >
              <CheckCircle2 size={15} className="flex-none" />
              <span>{notice}</span>
            </div>
          )}

          {error && (
            <div className="mf-login-error mb-4" role="alert">
              <AlertCircle size={16} className="flex-none" />
              <span>{error}</span>
            </div>
          )}

          <form onSubmit={handleSubmit} className="flex flex-col gap-4">
            <MfPasswordInput
              label={upgrade ? '原密码' : '访问密码'}
              name="password"
              autoFocus
              placeholder="请输入管理员密码"
              leftIcon={<Lock size={15} />}
              autoComplete="current-password"
              maxLength={256}
              required
              className="h-[44px] rounded-[11px]"
              style={{ background: 'var(--mf-glass-input)' }}
              value={password}
              onChange={e => {
                setPassword(e.currentTarget.value)
                setError('')
                if (upgrade) { setUpgrade(false); setNext(''); setConfirm('') }
              }}
              disabled={mutation.isPending}
            />

            {upgrade && (
              <NewPasswordFields
                password={next}
                confirm={confirm}
                disabled={mutation.isPending}
                onPassword={setNext}
                onConfirm={setConfirm}
              />
            )}

            <label className="flex items-start gap-2.5 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={remember}
                disabled={mutation.isPending}
                onChange={e => setRemember(e.currentTarget.checked)}
                className="mt-0.5 h-4 w-4 accent-[#2c2f34] rounded"
              />
              <span className="flex flex-col">
                <span className="text-[13px] font-medium" style={{ color: 'var(--mf-ink)' }}>
                  保持登录（30 天）
                </span>
                <span className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>
                  关闭标签页后无需重新登录，高危操作仍需二次验证
                </span>
              </span>
            </label>

            <MfButton
              type="submit"
              variant="primary"
              size="lg"
              loading={mutation.isPending}
              rightIcon={<ArrowRight size={15} />}
              className="w-full mt-1"
            >
              {upgrade ? '更新密码并登录' : '登录工作台'}
            </MfButton>
          </form>

          {runtime?.override_active && (
            <div className="mt-4 pt-3 border-t text-center text-[11.5px]" style={{ borderColor: 'var(--mf-border)', color: 'var(--mf-muted)' }}>
              当前处于内置安全主题回退模式 ·{' '}
              <a href="/?theme=active" className="underline" style={{ color: 'var(--mf-accent)' }}>
                恢复已启用主题
              </a>
            </div>
          )}
        </section>
      </main>
    </div>
  )
}
