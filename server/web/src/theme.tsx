import { createContext, useCallback, useContext, useEffect, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { themeRuntimeKey, themesApi } from './sdk/themes'
import type { ThemeRuntimeInfo } from './sdk/themes'

export type ColorSchemePreference = 'light' | 'dark' | 'auto'

const COLOR_KEY = 'ghosthand-theme'
const SIDEBAR_KEY = 'maofan-sidebar'
const NAV_KEY = 'maofan-nav'

function readSavedColorScheme(): ColorSchemePreference {
  try {
    const raw = localStorage.getItem(COLOR_KEY)
    if (raw === 'light' || raw === 'dark' || raw === 'auto') return raw
  } catch { /* ignore */ }
  return 'auto'
}

function readSavedSidebarCollapsed(): boolean {
  try {
    return localStorage.getItem(SIDEBAR_KEY) === 'collapsed'
  } catch {
    return false
  }
}

function computeIsDark(pref: ColorSchemePreference): boolean {
  if (pref === 'dark') return true
  if (pref === 'light') return false
  return typeof window !== 'undefined' && window.matchMedia?.('(prefers-color-scheme: dark)').matches
}

export type MaofanThemeContextValue = {
  colorScheme: ColorSchemePreference
  resolvedDark: boolean
  setColorScheme: (next: ColorSchemePreference) => void
  toggleColorScheme: () => void
  sidebarCollapsed: boolean
  setSidebarCollapsed: (collapsed: boolean) => void
  toggleSidebar: () => void
  navLayout: 'side' | 'top'
  brandTitle: string
  loginGradient: string
  compactDensity: boolean
  showFooter: boolean
  runtime: ThemeRuntimeInfo | undefined
}

const MaofanThemeContext = createContext<MaofanThemeContextValue | null>(null)

export function MaofanThemeProvider({ children }: { children: ReactNode }) {
  const [colorScheme, setColorSchemeState] = useState<ColorSchemePreference>(readSavedColorScheme)
  const [resolvedDark, setResolvedDark] = useState<boolean>(() => computeIsDark(readSavedColorScheme()))
  const [sidebarCollapsed, setSidebarCollapsedState] = useState<boolean>(readSavedSidebarCollapsed)

  const runtimeQuery = useQuery({
    queryKey: themeRuntimeKey,
    queryFn: ({ signal }) => themesApi.runtime(signal),
    staleTime: 60_000,
    retry: false,
  })

  const runtime = runtimeQuery.data
  const cfg = runtime?.config ?? {}
  const navLayout: 'side' | 'top' = cfg.nav_layout === 'top' ? 'top' : 'side'
  const brandTitle = typeof cfg.brand_title === 'string' && cfg.brand_title.trim()
    ? cfg.brand_title.trim()
    : 'GhostHand'
  const loginGradient = typeof cfg.login_gradient === 'string' && ['0', '1', '2', '3'].includes(cfg.login_gradient)
    ? cfg.login_gradient
    : '0'
  const compactDensity = Boolean(cfg.compact_density)
  const showFooter = cfg.show_footer !== false

  const setColorScheme = useCallback((next: ColorSchemePreference) => {
    setColorSchemeState(next)
    try {
      localStorage.setItem(COLOR_KEY, next)
    } catch { /* ignore */ }
  }, [])

  const toggleColorScheme = useCallback(() => {
    setColorScheme(resolvedDark ? 'light' : 'dark')
  }, [resolvedDark, setColorScheme])

  const setSidebarCollapsed = useCallback((collapsed: boolean) => {
    setSidebarCollapsedState(collapsed)
    try {
      if (collapsed) localStorage.setItem(SIDEBAR_KEY, 'collapsed')
      else localStorage.removeItem(SIDEBAR_KEY)
    } catch { /* ignore */ }
  }, [])

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed(!sidebarCollapsed)
  }, [sidebarCollapsed, setSidebarCollapsed])

  useEffect(() => {
    const sync = () => {
      const dark = computeIsDark(colorScheme)
      setResolvedDark(dark)
      document.documentElement.setAttribute('data-darkmode', String(dark))
    }
    sync()
    if (colorScheme !== 'auto' || !window.matchMedia) return
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    mq.addEventListener('change', sync)
    return () => mq.removeEventListener('change', sync)
  }, [colorScheme])

  useEffect(() => {
    if (sidebarCollapsed) document.documentElement.setAttribute('data-sidebar', 'collapsed')
    else document.documentElement.removeAttribute('data-sidebar')
  }, [sidebarCollapsed])

  useEffect(() => {
    if (navLayout === 'top') {
      document.documentElement.setAttribute('data-nav', 'top')
      try { localStorage.setItem(NAV_KEY, 'top') } catch { /* ignore */ }
    } else {
      document.documentElement.removeAttribute('data-nav')
      try { localStorage.removeItem(NAV_KEY) } catch { /* ignore */ }
    }
  }, [navLayout])

  useEffect(() => {
    if (compactDensity) document.documentElement.setAttribute('data-density', 'compact')
    else document.documentElement.removeAttribute('data-density')
  }, [compactDensity])

  useEffect(() => {
    document.title = brandTitle
  }, [brandTitle])

  const value = useMemo<MaofanThemeContextValue>(() => ({
    colorScheme,
    resolvedDark,
    setColorScheme,
    toggleColorScheme,
    sidebarCollapsed,
    setSidebarCollapsed,
    toggleSidebar,
    navLayout,
    brandTitle,
    loginGradient,
    compactDensity,
    showFooter,
    runtime,
  }), [
    colorScheme,
    resolvedDark,
    setColorScheme,
    toggleColorScheme,
    sidebarCollapsed,
    setSidebarCollapsed,
    toggleSidebar,
    navLayout,
    brandTitle,
    loginGradient,
    compactDensity,
    showFooter,
    runtime,
  ])

  return (
    <MaofanThemeContext.Provider value={value}>
      {children}
    </MaofanThemeContext.Provider>
  )
}

export function useMaofanTheme(): MaofanThemeContextValue {
  const ctx = useContext(MaofanThemeContext)
  if (!ctx) throw new Error('useMaofanTheme must be used within MaofanThemeProvider')
  return ctx
}
