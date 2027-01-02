import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import type { ReactNode } from 'react'

export type SettingsSection = 'appearance' | 'model' | 'storage' | 'security' | 'mcp' | 'audio' | 'probe'

export type ParsedRoute =
  | { kind: 'overview' }
  | { kind: 'pairing' }
  | { kind: 'free_chat' }
  | { kind: 'device'; deviceId: string }
  | { kind: 'device_chat'; deviceId: string }
  | { kind: 'device_probe'; deviceId: string }
  | { kind: 'device_terminal'; deviceId: string }
  | { kind: 'device_files'; deviceId: string }
  | { kind: 'device_music'; deviceId: string }
  | { kind: 'device_sms'; deviceId: string }
  | { kind: 'settings'; section: SettingsSection }
  | { kind: 'not_found'; path: string }

const VALID_SETTINGS_SECTIONS: ReadonlySet<string> = new Set([
  'appearance', 'model', 'storage', 'security', 'mcp', 'audio', 'probe',
])

function safeDecode(segment: string): string | null {
  try {
    return decodeURIComponent(segment)
  } catch {
    return null
  }
}

export function parseRoute(pathname: string): ParsedRoute {
  const clean = pathname.replace(/\/+$/, '') || '/'
  if (clean === '/') return { kind: 'overview' }
  if (clean === '/chat') return { kind: 'free_chat' }
  if (clean === '/devices/new') return { kind: 'pairing' }
  if (clean === '/settings/account') return { kind: 'settings', section: 'security' }
  if (clean === '/settings') return { kind: 'settings', section: 'appearance' }

  const parts = clean.slice(1).split('/')
  if (parts[0] === 'settings' && parts.length === 2) {
    if (VALID_SETTINGS_SECTIONS.has(parts[1])) {
      return { kind: 'settings', section: parts[1] as SettingsSection }
    }
    return { kind: 'not_found', path: pathname }
  }

  if (parts[0] === 'devices' && (parts.length === 2 || parts.length === 3)) {
    const deviceId = safeDecode(parts[1])
    if (!deviceId || deviceId === 'new') return { kind: 'not_found', path: pathname }
    if (parts.length === 2) return { kind: 'device', deviceId }
    switch (parts[2]) {
      case 'chat': return { kind: 'device_chat', deviceId }
      case 'probe': return { kind: 'device_probe', deviceId }
      case 'terminal': return { kind: 'device_terminal', deviceId }
      case 'files': return { kind: 'device_files', deviceId }
      case 'music': return { kind: 'device_music', deviceId }
      case 'sms': return { kind: 'device_sms', deviceId }
      default: return { kind: 'not_found', path: pathname }
    }
  }

  return { kind: 'not_found', path: pathname }
}

/** Validate a post-login deep-link target against same-origin registered SPA routes (Stage 2 §1). */
export function sanitizeRedirectTarget(rawPath: string): string {
  if (!rawPath || !rawPath.startsWith('/') || rawPath.startsWith('//')) return '/'
  try {
    const url = new URL(rawPath, window.location.origin)
    if (url.origin !== window.location.origin) return '/'
    const parsed = parseRoute(url.pathname)
    if (parsed.kind === 'not_found') return '/'
    return url.pathname + url.search
  } catch {
    return '/'
  }
}

export const deviceDetailPath = (id: string) => `/devices/${encodeURIComponent(id)}`
export const deviceFilesPath = (id: string) => `/devices/${encodeURIComponent(id)}/files`
export const deviceChatPath = (id: string) => `/devices/${encodeURIComponent(id)}/chat`
export const deviceProbePath = (id: string, query?: { tab?: 'host' | 'latency'; target?: string; window?: string }) => {
  const base = `/devices/${encodeURIComponent(id)}/probe`
  if (!query?.tab && !query?.target && !query?.window) return base
  const params = new URLSearchParams()
  if (query.tab) params.set('tab', query.tab)
  if (query.target) params.set('target', query.target)
  if (query.window) params.set('window', query.window)
  return `${base}?${params.toString()}`
}
export const deviceTerminalPath = (id: string, shell?: string) =>
  `/devices/${encodeURIComponent(id)}/terminal` + (shell ? `?shell=${encodeURIComponent(shell)}` : '')
export const deviceMusicPath = (id: string) => `/devices/${encodeURIComponent(id)}/music`
export const deviceSmsPath = (id: string) => `/devices/${encodeURIComponent(id)}/sms`
export const settingsPath = (section: SettingsSection = 'appearance') => `/settings/${section}`

type NavigationGuard = (nextRoute: ParsedRoute) => boolean

type RouterContextValue = {
  pathname: string
  search: string
  route: ParsedRoute
  navigate: (to: string, options?: { replace?: boolean }) => void
  setSearchParams: (updater: (params: URLSearchParams) => void, replace?: boolean) => void
  registerGuard: (guard: NavigationGuard) => () => void
}

const RouterContext = createContext<RouterContextValue | null>(null)

export function RouterProvider({ children }: { children: ReactNode }) {
  const [loc, setLoc] = useState(() => ({
    pathname: window.location.pathname,
    search: window.location.search,
  }))
  const locRef = useRef(loc)
  locRef.current = loc
  const [guards] = useState(() => new Set<NavigationGuard>())

  useEffect(() => {
    const onPopState = () => {
      const nextRoute = parseRoute(window.location.pathname)
      // 浏览器前进/后退时同样触发未保存表单守卫，拒绝离开则恢复原地址（W2 修复）。
      for (const guard of guards) {
        if (!guard(nextRoute)) {
          const prev = locRef.current
          window.history.pushState(null, '', prev.pathname + prev.search)
          return
        }
      }
      setLoc({ pathname: window.location.pathname, search: window.location.search })
    }
    window.addEventListener('popstate', onPopState)
    return () => window.removeEventListener('popstate', onPopState)
  }, [guards])

  const navigate = useCallback((to: string, options?: { replace?: boolean }) => {
    const url = new URL(to, window.location.origin)
    if (url.pathname === window.location.pathname && url.search === window.location.search) return
    const nextRoute = parseRoute(url.pathname)
    for (const guard of guards) {
      if (!guard(nextRoute)) return
    }
    const next = url.pathname + url.search
    if (options?.replace) window.history.replaceState(null, '', next)
    else window.history.pushState(null, '', next)
    setLoc({ pathname: url.pathname, search: url.search })
  }, [guards])

  const setSearchParams = useCallback((updater: (params: URLSearchParams) => void, replace = true) => {
    const params = new URLSearchParams(window.location.search)
    updater(params)
    const qs = params.toString()
    const next = window.location.pathname + (qs ? `?${qs}` : '')
    if (replace) window.history.replaceState(null, '', next)
    else window.history.pushState(null, '', next)
    setLoc({ pathname: window.location.pathname, search: qs ? `?${qs}` : '' })
  }, [])

  const registerGuard = useCallback((guard: NavigationGuard) => {
    guards.add(guard)
    return () => { guards.delete(guard) }
  }, [guards])

  const route = useMemo(() => parseRoute(loc.pathname), [loc.pathname])

  const value = useMemo<RouterContextValue>(
    () => ({ pathname: loc.pathname, search: loc.search, route, navigate, setSearchParams, registerGuard }),
    [loc.pathname, loc.search, route, navigate, setSearchParams, registerGuard],
  )

  return <RouterContext.Provider value={value}>{children}</RouterContext.Provider>
}

export function useRouter(): RouterContextValue {
  const ctx = useContext(RouterContext)
  if (!ctx) throw new Error('useRouter must be used inside RouterProvider')
  return ctx
}
