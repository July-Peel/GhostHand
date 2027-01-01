import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { QueryClient, QueryClientProvider, useQuery, useQueryClient } from '@tanstack/react-query'
import { Hand, Moon, Sun } from 'lucide-react'
import './styles.css'
import { api, errorText, sessionKey } from './api'
import { RouterProvider, sanitizeRedirectTarget, useRouter } from './app/router'
import { WorkspaceShell } from './app/WorkspaceShell'
import { SessionSecurity } from './security'
import { LoginPage } from './pages/Login'
import { useDraftsStore } from './state/drafts'
import { useOverviewStore } from './state/overview'
import { usePlayerStore } from './state/player'
import { useProbeStore } from './state/probeStore'
import { MaofanThemeProvider, useMaofanTheme } from './theme'
import { MfButton, MfSpinner } from './ui/Primitives'
import { ToastViewport } from './ui/Toast'

if (import.meta.env.PROD && 'serviceWorker' in navigator) {
  void navigator.serviceWorker.register('/sw.js').catch(error => console.warn('GhostHand PWA', error))
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })

export function Brand({ compact = false }: { compact?: boolean }) {
  const { brandTitle } = useMaofanTheme()
  return (
    <span className="mf-brand-wrap" title={brandTitle}>
      {!compact && <span className="mf-brand-name">{brandTitle}</span>}
      <span className="mf-brand-pill" aria-hidden="true">
        <Hand size={compact ? 16 : 13} strokeWidth={2.2} />
      </span>
    </span>
  )
}

export function ColorSchemeToggle() {
  const { resolvedDark, setColorScheme } = useMaofanTheme()

  return (
    <div className="mf-mode-switch" role="group" aria-label="深浅模式切换">
      <button
        type="button"
        className={`mf-mode-btn ${!resolvedDark ? 'is-active' : ''}`}
        title="浅色模式"
        aria-label="浅色模式"
        onClick={() => setColorScheme('light')}
      >
        <Sun size={14} />
      </button>
      <button
        type="button"
        className={`mf-mode-btn ${resolvedDark ? 'is-active' : ''}`}
        title="深色模式"
        aria-label="深色模式"
        onClick={() => setColorScheme('dark')}
      >
        <Moon size={14} />
      </button>
    </div>
  )
}

function App() {
  const client = useQueryClient()
  const { pathname, search, navigate } = useRouter()
  const [loginNotice, setLoginNotice] = useState('')
  const [deepLinkTarget] = useState(() => sanitizeRedirectTarget(pathname + search))
  const session = useQuery({ queryKey: sessionKey, queryFn: ({ signal }) => api.session(signal) })

  useEffect(() => {
    function clearSession() {
      useDraftsStore.getState().clearAll()
      useOverviewStore.getState().reset()
      usePlayerStore.getState().clearAll()
      useProbeStore.getState().clearAll()
      void client.cancelQueries({ queryKey: sessionKey })
      client.setQueryData(sessionKey, null)
      client.removeQueries({ predicate: query => query.queryKey[0] !== sessionKey[0] })
    }
    window.addEventListener('ghosthand:unauthorized', clearSession)
    return () => window.removeEventListener('ghosthand:unauthorized', clearSession)
  }, [client])

  if (session.isPending) {
    return (
      <div className="flex h-[100dvh] items-center justify-center gap-2.5" style={{ background: 'var(--mf-bg)' }}>
        <MfSpinner size={18} />
        <span className="text-[13px]" style={{ color: 'var(--mf-muted)' }}>正在加载工作台…</span>
      </div>
    )
  }

  if (session.isError && session.data === undefined) {
    return (
      <div className="flex h-[100dvh] flex-col items-center justify-center gap-3 p-6" style={{ background: 'var(--mf-bg)' }}>
        <div className="text-[13.5px] font-medium" role="alert" style={{ color: 'var(--mf-danger-fg)' }}>
          {errorText(session.error)}
        </div>
        <MfButton size="sm" onClick={() => void session.refetch()}>重试</MfButton>
      </div>
    )
  }

  if (!session.data) {
    return (
      <LoginPage
        notice={loginNotice}
        onLogin={value => {
          setLoginNotice('')
          client.setQueryData(sessionKey, value)
          navigate(deepLinkTarget, { replace: true })
        }}
      />
    )
  }

  return (
    <>
      <SessionSecurity key={session.data.csrf_token} csrf={session.data.csrf_token} />
      <WorkspaceShell
        session={session.data}
        onPasswordChanged={() => {
          setLoginNotice('密码已更新，请重新登录。')
          window.dispatchEvent(new Event('ghosthand:unauthorized'))
        }}
      />
    </>
  )
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <MaofanThemeProvider>
        <ToastViewport />
        <RouterProvider>
          <App />
        </RouterProvider>
      </MaofanThemeProvider>
    </QueryClientProvider>
  </StrictMode>,
)
