import { create } from 'zustand'
import type { DevicePlaybackState, MusicCandidate, MusicDownloadJob } from '../services/music'

type DeviceMusicState = {
  keyword: string
  platform: string
  page: number
  total: number
  searchGeneration: number
  searching: boolean
  searchError: string | null
  candidates: MusicCandidate[]
  partialErrors: { platform: string; error: string }[]
  playback: DevicePlaybackState | null
  downloads: MusicDownloadJob[]
}

const createEmpty = (): DeviceMusicState => ({
  keyword: '',
  platform: 'all',
  page: 1,
  total: 0,
  searchGeneration: 0,
  searching: false,
  searchError: null,
  candidates: [],
  partialErrors: [],
  playback: null,
  downloads: [],
})

type PlayerStore = {
  byDevice: Record<string, DeviceMusicState>
  getDeviceState: (deviceId: string) => DeviceMusicState
  setQuery: (deviceId: string, keyword: string, platform?: string) => void
  setPage: (deviceId: string, page: number) => void
  beginSearch: (deviceId: string) => number
  completeSearch: (
    deviceId: string,
    generation: number,
    candidates: MusicCandidate[],
    partialErrors: { platform: string; error: string }[],
    total?: number,
  ) => boolean
  failSearch: (deviceId: string, generation: number, message: string) => void
  setPlayback: (deviceId: string, playback: DevicePlaybackState | null) => void
  setDownloads: (deviceId: string, downloads: MusicDownloadJob[]) => void
  upsertDownload: (deviceId: string, job: MusicDownloadJob) => void
  clearAll: () => void
}

export const usePlayerStore = create<PlayerStore>((set, get) => ({
  byDevice: {},

  getDeviceState: deviceId => get().byDevice[deviceId] ?? createEmpty(),

  setQuery: (deviceId, keyword, platform) => set(state => {
    const prev = state.byDevice[deviceId] ?? createEmpty()
    return {
      byDevice: {
        ...state.byDevice,
        [deviceId]: {
          ...prev,
          keyword,
          platform: platform ?? prev.platform,
          page: 1,
          total: 0,
          searchGeneration: prev.searchGeneration + 1,
          searching: false,
          searchError: null,
          candidates: [],
          partialErrors: [],
        },
      },
    }
  }),

  setPage: (deviceId, page) => set(state => {
    const current = state.byDevice[deviceId]
    if (!current || !Number.isInteger(page) || page < 1 || page > 20 || page === current.page) return state
    return {
      byDevice: {
        ...state.byDevice,
        [deviceId]: {
          ...current, page, searchGeneration: current.searchGeneration + 1,
          candidates: [], partialErrors: [], searching: true, searchError: null,
        },
      },
    }
  }),

  beginSearch: deviceId => {
    const prev = get().byDevice[deviceId] ?? createEmpty()
    const nextGen = prev.searchGeneration + 1
    set(state => ({
      byDevice: {
        ...state.byDevice,
        [deviceId]: {
          ...(state.byDevice[deviceId] ?? createEmpty()),
          searchGeneration: nextGen,
          searching: true,
          searchError: null,
        },
      },
    }))
    return nextGen
  },

  completeSearch: (deviceId, generation, candidates, partialErrors, total) => {
    const current = get().byDevice[deviceId]
    // Drop out-of-order late responses (Stage 2 B05 #2 & B-T06).
    if (!current || current.searchGeneration !== generation) return false
    set(state => ({
      byDevice: {
        ...state.byDevice,
        [deviceId]: {
          ...current,
          searching: false,
          searchError: null,
          candidates,
          total: total ?? candidates.length,
          partialErrors,
        },
      },
    }))
    return true
  },

  failSearch: (deviceId, generation, message) => {
    const current = get().byDevice[deviceId]
    if (!current || current.searchGeneration !== generation) return
    set(state => ({
      byDevice: {
        ...state.byDevice,
        [deviceId]: {
          ...current,
          searching: false,
          searchError: message,
        },
      },
    }))
  },

  setPlayback: (deviceId, playback) => set(state => {
    const prev = state.byDevice[deviceId] ?? createEmpty()
    return {
      byDevice: { ...state.byDevice, [deviceId]: { ...prev, playback } },
    }
  }),

  setDownloads: (deviceId, downloads) => set(state => {
    const prev = state.byDevice[deviceId] ?? createEmpty()
    return {
      byDevice: { ...state.byDevice, [deviceId]: { ...prev, downloads } },
    }
  }),

  upsertDownload: (deviceId, job) => set(state => {
    const prev = state.byDevice[deviceId] ?? createEmpty()
    const idx = prev.downloads.findIndex(d => d.job_id === job.job_id)
    const next = idx >= 0
      ? prev.downloads.map((d, i) => i === idx ? job : d)
      : [job, ...prev.downloads]
    return {
      byDevice: { ...state.byDevice, [deviceId]: { ...prev, downloads: next } },
    }
  }),

  clearAll: () => set({ byDevice: {} }),
}))
