import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { QueryClient, QueryClientProvider, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  ActionIcon,
  Button,
  Center,
  Group,
  Loader,
  MantineProvider,
  Stack,
  Text,
  ThemeIcon,
  Tooltip,
  useComputedColorScheme,
  useMantineColorScheme,
} from '@mantine/core'
import { ModalsProvider } from '@mantine/modals'
import { Notifications } from '@mantine/notifications'
import { Hand, Moon, Sun } from 'lucide-react'
import '@mantine/core/styles.css'
import '@mantine/notifications/styles.css'
import '@mantine/spotlight/styles.css'
import '@mantine/charts/styles.css'
import '@mantine/dropzone/styles.css'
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
import { colorSchemeManager, theme } from './theme'

if (import.meta.env.PROD && 'serviceWorker' in navigator) {
  void navigator.serviceWorker.register('/sw.js').catch(error => console.warn('GhostHand PWA', error))
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })

export function Brand() {
  return (
    <Group gap={8} wrap="nowrap">
      <ThemeIcon size={30} radius="md" variant="gradient" gradient={{ from: 'indigo', to: 'violet', deg: 135 }}>
        <Hand size={16} aria-hidden="true" />
      </ThemeIcon>
      <Text fw={700} size="md" style={{ letterSpacing: '-0.02em' }}>
        GhostHand
      </Text>
    </Group>
  )
}

export function ColorSchemeToggle() {
  const { setColorScheme } = useMantineColorScheme()
  const computed = useComputedColorScheme('light', { getInitialValueInEffect: true })
  const isDark = computed === 'dark'

  return (
    <Tooltip label={isDark ? '浅色模式' : '深色模式'}>
      <ActionIcon
        variant="subtle"
        color="gray"
        size="lg"
        radius="md"
        aria-label={isDark ? '切换浅色模式' : '切换深色模式'}
        onClick={() => setColorScheme(isDark ? 'light' : 'dark')}
      >
        {isDark ? <Sun size={18} /> : <Moon size={18} />}
      </ActionIcon>
    </Tooltip>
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
      <Center h="100dvh">
        <Group gap="sm">
          <Loader size="sm" />
          <Text size="sm" c="dimmed">正在加载工作台</Text>
        </Group>
      </Center>
    )
  }

  if (session.isError && session.data === undefined) {
    return (
      <Center h="100dvh" p="md">
        <Stack align="center" gap="sm">
          <Text c="red" size="sm" role="alert">{errorText(session.error)}</Text>
          <Button variant="default" size="sm" onClick={() => void session.refetch()}>重试</Button>
        </Stack>
      </Center>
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
    <MantineProvider theme={theme} defaultColorScheme="auto" colorSchemeManager={colorSchemeManager}>
      <ModalsProvider labels={{ confirm: '确认', cancel: '取消' }}>
        <Notifications position="top-right" autoClose={3200} />
        <QueryClientProvider client={queryClient}>
          <RouterProvider>
            <App />
          </RouterProvider>
        </QueryClientProvider>
      </ModalsProvider>
    </MantineProvider>
  </StrictMode>,
)
