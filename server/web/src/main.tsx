/**
 * GhostHand 2.0 Web 工作台入口：挂载双主题状态管理、Pin-UI 登录视图与主工作台外壳。
 */
import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { QueryClient, QueryClientProvider, useQuery, useQueryClient } from '@tanstack/react-query'
import { Hand, LoaderCircle } from 'lucide-react'
import { api, errorText, sessionKey } from './api'
import { RouterProvider, sanitizeRedirectTarget, useRouter } from './app/router'
import { WorkspaceShell } from './app/WorkspaceShell'
import { HaloSignIn } from './components/pin-ui/HaloSignIn'
import { CompactThemeToggle } from './components/pin-ui/ThemeSwitch'
import type { ThemeMode } from './components/pin-ui/models'
import { useDraftsStore } from './state/drafts'
import { useOverviewStore } from './state/overview'
import { usePlayerStore } from './state/player'
import { useProbeStore } from './state/probeStore'
import './styles.css'

if (import.meta.env.PROD && 'serviceWorker' in navigator) {
  void navigator.serviceWorker.register('/sw.js').catch(error => console.warn('GhostHand PWA', error))
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })

/**
 * 渲染工作台顶栏品牌标识组件。
 */
export function Brand() {
  return (
    <div className="brand">
      <span className="brand-mark"><Hand size={18} aria-hidden="true" /></span>
      <span>GhostHand</span>
    </div>
  )
}

/**
 * 读取本地持久化或系统首选的双主题初始值。
 */
function initialTheme(): ThemeMode {
  const saved = localStorage.getItem('ghosthand-theme')
  if (saved === 'light' || saved === 'dark') return saved
  return matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
}

/**
 * 应用根组件：同步双主题 DOM 属性、维护登录会话与工作台路由入口。
 */
function App() {
  const client = useQueryClient()
  const { pathname, search, navigate } = useRouter()
  const [theme, setTheme] = useState<ThemeMode>(initialTheme)
  const [loginNotice, setLoginNotice] = useState('')
  const [deepLinkTarget] = useState(() => sanitizeRedirectTarget(pathname + search))
  const session = useQuery({ queryKey: sessionKey, queryFn: ({ signal }) => api.session(signal) })

  useEffect(() => {
    document.documentElement.dataset.theme = theme
    document.documentElement.classList.toggle('dark', theme === 'dark')
    localStorage.setItem('ghosthand-theme', theme)
  }, [theme])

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
    return <main className="centered-state" role="status"><LoaderCircle size={20} className="spin" /> 正在加载工作台</main>
  }
  if (session.isError && session.data === undefined) {
    return (
      <main className="centered-state">
        <p role="alert">{errorText(session.error)}</p>
        <button className="secondary-button" onClick={() => void session.refetch()}>重试</button>
      </main>
    )
  }
  if (!session.data) {
    return (
      <HaloSignIn
        onLogin={value => {
          setLoginNotice('')
          client.setQueryData(sessionKey, value)
          navigate(deepLinkTarget, { replace: true })
        }}
        theme={theme}
        onThemeChange={setTheme}
        notice={loginNotice}
      />
    )
  }
  return (
    <WorkspaceShell
      session={session.data}
      brand={<Brand />}
      theme={theme}
      onThemeChange={setTheme}
      themeButton={<CompactThemeToggle theme={theme} onChange={setTheme} />}
      onPasswordChanged={() => {
        setLoginNotice('管理员密码已更新，请使用新密码登录。')
        window.dispatchEvent(new Event('ghosthand:unauthorized'))
      }}
    />
  )
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <RouterProvider>
        <App />
      </RouterProvider>
    </QueryClientProvider>
  </StrictMode>,
)
