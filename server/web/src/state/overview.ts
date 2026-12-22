import { create } from 'zustand'

type OverviewState = {
  filter: string
  group: string
  scrollTop: number
  lastFocusedDeviceId: string | null
  setFilter: (filter: string) => void
  setGroup: (group: string) => void
  setScrollTop: (scrollTop: number) => void
  setLastFocusedDeviceId: (id: string | null) => void
  reset: () => void
}

export const useOverviewStore = create<OverviewState>(set => ({
  filter: '',
  group: 'all',
  scrollTop: 0,
  lastFocusedDeviceId: null,
  setFilter: filter => set({ filter }),
  setGroup: group => set({ group }),
  setScrollTop: scrollTop => set({ scrollTop }),
  setLastFocusedDeviceId: lastFocusedDeviceId => set({ lastFocusedDeviceId }),
  reset: () => set({ filter: '', group: 'all', scrollTop: 0, lastFocusedDeviceId: null }),
}))
