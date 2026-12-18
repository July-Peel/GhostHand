/** Checks reduced-motion preference and constrained viewport conditions (Stage 2 B03 #6). */

export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return true
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

export function isConstrainedViewport(): boolean {
  if (typeof window === 'undefined') return true
  return window.innerWidth < 640
}

export function shouldUseFullLiquidMotion(): boolean {
  return !prefersReducedMotion() && !isConstrainedViewport()
}
