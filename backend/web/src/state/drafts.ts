import { create } from 'zustand'
import type { PendingImage } from '../chat-images'

export type DraftAttachment = PendingImage & { id: number }

type DeviceDraft = {
  text: string
  images: DraftAttachment[]
  scrollTop: number | null
}

type DraftsState = {
  byDevice: Record<string, DeviceDraft>
  nextImageId: number
  getDraft: (deviceId: string) => DeviceDraft
  setText: (deviceId: string, text: string) => void
  addImages: (deviceId: string, images: PendingImage[]) => void
  removeImage: (deviceId: string, imageId: number) => void
  removeSentImages: (deviceId: string, ids: Set<number>) => void
  setScrollTop: (deviceId: string, scrollTop: number) => void
  clearDevice: (deviceId: string) => void
  clearAll: () => void
}

const EMPTY_DRAFT: DeviceDraft = { text: '', images: [], scrollTop: null }

function revokePreviewIfBlob(preview: string) {
  if (preview.startsWith('blob:')) {
    try {
      URL.revokeObjectURL(preview)
    } catch {
      // Ignore cleanup errors.
    }
  }
}

export const useDraftsStore = create<DraftsState>((set, get) => ({
  byDevice: {},
  nextImageId: 1,

  getDraft: deviceId => get().byDevice[deviceId] ?? EMPTY_DRAFT,

  setText: (deviceId, text) => set(state => {
    const prev = state.byDevice[deviceId] ?? EMPTY_DRAFT
    return {
      byDevice: { ...state.byDevice, [deviceId]: { ...prev, text } },
    }
  }),

  addImages: (deviceId, images) => set(state => {
    const prev = state.byDevice[deviceId] ?? EMPTY_DRAFT
    let nextId = state.nextImageId
    const appended: DraftAttachment[] = images.map(img => ({ ...img, id: nextId++ }))
    return {
      nextImageId: nextId,
      byDevice: {
        ...state.byDevice,
        [deviceId]: { ...prev, images: [...prev.images, ...appended] },
      },
    }
  }),

  removeImage: (deviceId, imageId) => set(state => {
    const prev = state.byDevice[deviceId]
    if (!prev) return state
    const target = prev.images.find(img => img.id === imageId)
    if (target) revokePreviewIfBlob(target.preview)
    return {
      byDevice: {
        ...state.byDevice,
        [deviceId]: { ...prev, images: prev.images.filter(img => img.id !== imageId) },
      },
    }
  }),

  removeSentImages: (deviceId, ids) => set(state => {
    const prev = state.byDevice[deviceId]
    if (!prev) return state
    for (const img of prev.images) {
      if (ids.has(img.id)) revokePreviewIfBlob(img.preview)
    }
    return {
      byDevice: {
        ...state.byDevice,
        [deviceId]: { ...prev, images: prev.images.filter(img => !ids.has(img.id)) },
      },
    }
  }),

  setScrollTop: (deviceId, scrollTop) => set(state => {
    const prev = state.byDevice[deviceId] ?? EMPTY_DRAFT
    return {
      byDevice: { ...state.byDevice, [deviceId]: { ...prev, scrollTop } },
    }
  }),

  clearDevice: deviceId => set(state => {
    const prev = state.byDevice[deviceId]
    if (prev) {
      for (const img of prev.images) revokePreviewIfBlob(img.preview)
    }
    const next = { ...state.byDevice }
    delete next[deviceId]
    return { byDevice: next }
  }),

  clearAll: () => set(state => {
    for (const draft of Object.values(state.byDevice)) {
      for (const img of draft.images) revokePreviewIfBlob(img.preview)
    }
    return { byDevice: {} }
  }),
}))
