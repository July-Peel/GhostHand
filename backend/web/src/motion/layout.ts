/** Stable anchor key registry and FLIP layout measurement (Stage 2 B03 #1, #2, #6). */

export type AnchorRect = {
  key: string
  x: number
  y: number
  width: number
  height: number
  colHint: number
  color: string
  platform: string
  label: string
}

const MAX_ANIMATED_DROPLETS = 12

type RegisteredAnchor = {
  element: HTMLElement
  platform: string
  label: string
  color: string
}

const registry = new Map<string, RegisteredAnchor>()

export function registerAnchor(
  key: string,
  element: HTMLElement,
  meta: { platform: string; label: string; color: string },
): () => void {
  registry.set(key, { element, ...meta })
  return () => {
    const current = registry.get(key)
    if (current?.element === element) {
      registry.delete(key)
    }
  }
}

export function getAnchorElement(key: string): HTMLElement | null {
  return registry.get(key)?.element ?? null
}

/** Measure visible registered anchors relative to viewport/container coordinates. */
export function snapshotVisibleAnchors(priorityKey?: string): Map<string, AnchorRect> {
  const result = new Map<string, AnchorRect>()
  if (typeof window === 'undefined') return result
  const vw = window.innerWidth
  const vh = window.innerHeight

  const candidates: AnchorRect[] = []
  for (const [key, entry] of registry.entries()) {
    const rect = entry.element.getBoundingClientRect()
    if (rect.width <= 0 || rect.height <= 0) continue
    const visible = rect.bottom > -24 && rect.top < vh + 24 && rect.right > -24 && rect.left < vw + 24
    if (!visible && key !== priorityKey) continue
    candidates.push({
      key,
      x: rect.left,
      y: rect.top,
      width: rect.width,
      height: rect.height,
      colHint: Math.max(0, Math.floor(rect.left / 300)),
      color: entry.color,
      platform: entry.platform,
      label: entry.label,
    })
  }

  // Clamp animated droplets to at most 12, always keeping priorityKey and settings if present.
  candidates.sort((a, b) => {
    if (a.key === priorityKey) return -1
    if (b.key === priorityKey) return 1
    if (a.key === 'settings') return -1
    if (b.key === 'settings') return 1
    return a.y - b.y || a.x - b.x
  })

  for (const item of candidates.slice(0, MAX_ANIMATED_DROPLETS)) {
    result.set(item.key, item)
  }
  return result
}
