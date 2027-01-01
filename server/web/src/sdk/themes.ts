import { post, request } from '../api'

export type ThemeConfigOption = {
  label: string
  value: string
}

export type ThemeConfigField = {
  key: string
  label: string
  type: 'text' | 'select' | 'boolean' | 'number' | 'color' | string
  default: unknown
  description?: string
  options?: ThemeConfigOption[]
}

export type ThemeManifest = {
  name: string
  short: string
  version: string
  description: string
  author: string
  url: string
  api_version: string
  config: ThemeConfigField[]
}

export type ThemeSummary = {
  short: string
  name: string
  version: string
  description: string
  author: string
  url: string
  api_version: string
  builtin: boolean
  active: boolean
  has_preview: boolean
  config_schema: ThemeConfigField[]
  config: Record<string, unknown>
}

export type ThemeListResponse = {
  active_theme: string
  override_active: boolean
  themes: ThemeSummary[]
}

export type ThemeRuntimeInfo = {
  active_theme: string
  effective_theme: string
  fallback_active: boolean
  override_active: boolean
  manifest: ThemeManifest
  config: Record<string, unknown>
}

export const themeRuntimeKey = ['theme-runtime'] as const
export const themesListKey = ['themes-list'] as const

export const themesApi = {
  runtime: (signal?: AbortSignal) =>
    request<ThemeRuntimeInfo>('/api/themes/runtime', { signal }),

  list: (signal?: AbortSignal) =>
    request<ThemeListResponse>('/api/themes', { signal }),

  setActive: (short: string, csrf: string) =>
    request<ThemeRuntimeInfo>('/api/themes/active', post({ short }, csrf)),

  install: (file: File, csrf: string) => {
    const body = new FormData()
    body.append('file', file, file.name)
    return request<{ theme: ThemeSummary }>('/api/themes/install', {
      method: 'POST',
      headers: { 'X-CSRF-Token': csrf },
      body,
    })
  },

  deleteTheme: (short: string, csrf: string) =>
    request<{ active_theme: string }>(
      `/api/themes/${encodeURIComponent(short)}/delete`,
      post({}, csrf),
    ),

  getConfig: (short: string, signal?: AbortSignal) =>
    request<{ config: Record<string, unknown> }>(
      `/api/themes/${encodeURIComponent(short)}/config`,
      { signal },
    ),

  saveConfig: (short: string, config: Record<string, unknown>, csrf: string) =>
    request<{ config: Record<string, unknown> }>(
      `/api/themes/${encodeURIComponent(short)}/config`,
      post({ config }, csrf),
    ),

  previewUrl: (short: string) => `/api/themes/${encodeURIComponent(short)}/preview`,
}
