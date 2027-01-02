import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { PointerEvent as ReactPointerEvent, RefObject } from 'react'

const DRAG_THRESHOLD_PX = 5
const SWAP_COOLDOWN_MS = 160
const INTERACTIVE_SELECTOR = 'button, a, input, select, textarea, [role="button"], [data-no-drag]'

export type ActiveDragSnapshot<T> = {
  id: string
  item: T
  width: number
  height: number
  blockedReason: string | null
  blockedTargetId: string | null
}

export type UseSortableListOptions<T> = {
  items: T[]
  getId: (item: T) => string
  disabled?: boolean
  /** When true, dragging can only start from elements marked with `data-drag-handle`. */
  handleOnly?: boolean
  /** Layout mode affects hit-testing margin and edge behavior. */
  layout: 'grid' | 'vertical'
  /** Optional scroll container for edge auto-scrolling while dragging. */
  scrollContainerRef?: RefObject<HTMLElement | null>
  /**
   * Optional boundary guard called before preview-swapping `draggedItem` to `targetItem`'s slot.
   * Return `true` to allow, or `false` / a non-empty string reason to block.
   */
  canSwap?: (
    draggedItem: T,
    targetItem: T,
    fromIndex: number,
    toIndex: number,
  ) => boolean | string
  /** Called once on drop when the order actually changed. */
  onCommit: (nextItems: T[], nextIds: string[]) => void
  /** Called if the user releases while hovering over a blocked target. */
  onBlockedDrop?: (reason: string) => void
}

function arrayMove<T>(list: readonly T[], from: number, to: number): T[] {
  const next = list.slice()
  const [moved] = next.splice(from, 1)
  next.splice(to, 0, moved)
  return next
}

function usePrefersReducedMotion(): boolean {
  const [reduced, setReduced] = useState(() =>
    typeof window !== 'undefined' && Boolean(window.matchMedia?.('(prefers-reduced-motion: reduce)').matches),
  )

  useEffect(() => {
    if (typeof window === 'undefined' || !window.matchMedia) return
    const mq = window.matchMedia('(prefers-reduced-motion: reduce)')
    const onChange = (e: MediaQueryListEvent) => setReduced(e.matches)
    setReduced(mq.matches)
    mq.addEventListener('change', onChange)
    return () => mq.removeEventListener('change', onChange)
  }, [])

  return reduced
}

export function useSortableList<T>({
  items,
  getId,
  disabled = false,
  handleOnly = false,
  layout,
  scrollContainerRef,
  canSwap,
  onCommit,
  onBlockedDrop,
}: UseSortableListOptions<T>) {
  const reducedMotion = usePrefersReducedMotion()
  const [draftIds, setDraftIds] = useState<string[] | null>(null)
  const [activeDrag, setActiveDrag] = useState<ActiveDragSnapshot<T> | null>(null)

  const containerElRef = useRef<HTMLElement | null>(null)
  const itemRefs = useRef<Map<string, HTMLElement>>(new Map())
  const prevRectsRef = useRef<Map<string, DOMRect>>(new Map())
  const overlayRef = useRef<HTMLDivElement | null>(null)
  const justDraggedAtRef = useRef<number>(0)
  const cleanupDragListenersRef = useRef<(() => void) | null>(null)

  const pressedRef = useRef<{
    id: string
    offsetX: number
    offsetY: number
    width: number
    height: number
  } | null>(null)

  const sessionRef = useRef<{
    id: string
    offsetX: number
    offsetY: number
    currentX: number
    currentY: number
    initialIds: string[]
    draftIds: string[]
    blockedReason: string | null
    blockedTargetId: string | null
    lastSwapAt: number
    lastSwapPair: string
    autoScrollRaf: number | null
    cancel: () => void
  } | null>(null)

  const latestRef = useRef({
    items,
    getId,
    disabled,
    handleOnly,
    layout,
    reducedMotion,
    scrollContainerRef,
    canSwap,
    onCommit,
    onBlockedDrop,
  })
  latestRef.current = {
    items,
    getId,
    disabled,
    handleOnly,
    layout,
    reducedMotion,
    scrollContainerRef,
    canSwap,
    onCommit,
    onBlockedDrop,
  }

  const itemsById = useMemo(() => {
    const map = new Map<string, T>()
    for (const item of items) {
      map.set(getId(item), item)
    }
    return map
  }, [items, getId])

  const orderedItems = useMemo(() => {
    if (!draftIds) return items
    const result: T[] = []
    const seen = new Set<string>()
    for (const id of draftIds) {
      const found = itemsById.get(id)
      if (found) {
        result.push(found)
        seen.add(id)
      }
    }
    for (const item of items) {
      const id = getId(item)
      if (!seen.has(id)) result.push(item)
    }
    return result
  }, [draftIds, items, itemsById, getId])

  const registerContainer = useCallback((el: HTMLElement | null) => {
    containerElRef.current = el
  }, [])

  const registerOverlay = useCallback((el: HTMLDivElement | null) => {
    overlayRef.current = el
    const s = sessionRef.current
    if (el && s) {
      el.style.transform = `translate3d(${s.currentX - s.offsetX}px, ${s.currentY - s.offsetY}px, 0)`
    }
  }, [])

  const registerItem = useCallback((id: string) => {
    return (el: HTMLElement | null) => {
      if (el) {
        itemRefs.current.set(id, el)
      } else {
        itemRefs.current.delete(id)
      }
    }
  }, [])

  // FLIP animation: smoothly glide displaced items into their new slots.
  useLayoutEffect(() => {
    const prev = prevRectsRef.current
    if (prev.size === 0) return
    prevRectsRef.current = new Map()
    if (latestRef.current.reducedMotion) return

    itemRefs.current.forEach((el, id) => {
      const oldRect = prev.get(id)
      if (!oldRect) return
      const newRect = el.getBoundingClientRect()
      const dx = oldRect.left - newRect.left
      const dy = oldRect.top - newRect.top
      if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) return

      el.style.transition = 'none'
      el.style.transform = `translate3d(${dx}px, ${dy}px, 0)`
      void el.offsetHeight

      const onEnd = (ev: TransitionEvent) => {
        if (ev.propertyName !== 'transform') return
        el.style.transition = ''
        el.removeEventListener('transitionend', onEnd)
      }
      el.addEventListener('transitionend', onEnd)
      el.style.transition = 'transform 220ms cubic-bezier(0.2, 0.8, 0.2, 1)'
      el.style.transform = ''
    })
  }, [draftIds])

  const stopAutoScroll = useCallback(() => {
    const s = sessionRef.current
    if (s && s.autoScrollRaf !== null) {
      window.cancelAnimationFrame(s.autoScrollRaf)
      s.autoScrollRaf = null
    }
  }, [])

  useEffect(() => {
    return () => {
      cleanupDragListenersRef.current?.()
      stopAutoScroll()
      document.body.style.cursor = ''
    }
  }, [stopAutoScroll])

  const captureRects = useCallback(() => {
    const next = new Map<string, DOMRect>()
    itemRefs.current.forEach((el, id) => {
      next.set(id, el.getBoundingClientRect())
    })
    prevRectsRef.current = next
  }, [])

  const evaluateHitAndSwap = useCallback((clientX: number, clientY: number) => {
    const s = sessionRef.current
    if (!s) return

    const { items: curItems, getId: curGetId, layout: curLayout, canSwap: curCanSwap } = latestRef.current
    const lookup = new Map(curItems.map(item => [curGetId(item), item]))
    const draggedItem = lookup.get(s.id)
    if (!draggedItem) return

    const fromIndex = s.draftIds.indexOf(s.id)
    if (fromIndex < 0) return

    let hitId: string | null = null
    let hitIndex = -1

    for (let i = 0; i < s.draftIds.length; i++) {
      const candidateId = s.draftIds[i]
      if (candidateId === s.id) continue
      const el = itemRefs.current.get(candidateId)
      if (!el) continue
      const rect = el.getBoundingClientRect()
      const padX = curLayout === 'grid' ? Math.min(18, rect.width * 0.08) : 0
      const padY = curLayout === 'grid'
        ? Math.min(18, rect.height * 0.1)
        : Math.min(8, rect.height * 0.14)

      const withinX = curLayout === 'vertical'
        ? clientX >= rect.left - 24 && clientX <= rect.right + 24
        : clientX >= rect.left + padX && clientX <= rect.right - padX
      const withinY = clientY >= rect.top + padY && clientY <= rect.bottom - padY

      if (withinX && withinY) {
        hitId = candidateId
        hitIndex = i
        break
      }
    }

    if (!hitId || hitIndex < 0) {
      if (s.blockedReason !== null || s.blockedTargetId !== null) {
        s.blockedReason = null
        s.blockedTargetId = null
        setActiveDrag(prev => (prev ? { ...prev, blockedReason: null, blockedTargetId: null } : null))
      }
      return
    }

    const targetItem = lookup.get(hitId)
    if (!targetItem) return

    const verdict = curCanSwap ? curCanSwap(draggedItem, targetItem, fromIndex, hitIndex) : true
    if (verdict !== true) {
      const reason = typeof verdict === 'string' && verdict.length > 0 ? verdict : '无法移动到该位置'
      if (s.blockedReason !== reason || s.blockedTargetId !== hitId) {
        s.blockedReason = reason
        s.blockedTargetId = hitId
        setActiveDrag(prev => (prev ? { ...prev, blockedReason: reason, blockedTargetId: hitId } : null))
      }
      return
    }

    if (s.blockedReason !== null || s.blockedTargetId !== null) {
      s.blockedReason = null
      s.blockedTargetId = null
      setActiveDrag(prev => (prev ? { ...prev, blockedReason: null, blockedTargetId: null } : null))
    }

    const now = performance.now()
    const pairKey = `${s.id}:${hitId}:${hitIndex}`
    if (s.lastSwapPair === pairKey && now - s.lastSwapAt < SWAP_COOLDOWN_MS) {
      return
    }

    captureRects()
    const nextDraft = arrayMove(s.draftIds, fromIndex, hitIndex)
    s.draftIds = nextDraft
    s.lastSwapAt = now
    s.lastSwapPair = `${s.id}:${hitId}:${fromIndex}`
    setDraftIds(nextDraft)
  }, [captureRects])

  const finishSession = useCallback((commit: boolean) => {
    stopAutoScroll()
    const s = sessionRef.current
    sessionRef.current = null
    pressedRef.current = null
    document.body.style.cursor = ''

    if (!s) {
      setDraftIds(null)
      setActiveDrag(null)
      return
    }

    justDraggedAtRef.current = Date.now()
    const { items: curItems, getId: curGetId, onCommit: curCommit, onBlockedDrop: curBlocked } = latestRef.current

    if (commit) {
      const changed =
        s.draftIds.length === s.initialIds.length &&
        s.draftIds.some((id, idx) => id !== s.initialIds[idx])

      if (changed) {
        const lookup = new Map(curItems.map(item => [curGetId(item), item]))
        const nextItems = s.draftIds
          .map(id => lookup.get(id))
          .filter((item): item is T => item !== undefined)
        if (nextItems.length === s.draftIds.length) {
          curCommit(nextItems, s.draftIds)
        }
      }
      if (s.blockedReason) {
        curBlocked?.(s.blockedReason)
      }
    }

    setDraftIds(null)
    setActiveDrag(null)
  }, [stopAutoScroll])

  useEffect(() => {
    if (disabled && sessionRef.current) {
      const cancelFn = sessionRef.current.cancel
      finishSession(false)
      cancelFn()
    }
  }, [disabled, finishSession])

  // Escape key cancellation.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && sessionRef.current) {
        const cancelFn = sessionRef.current.cancel
        finishSession(false)
        cancelFn()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [finishSession])

  const onContainerPointerDownCapture = useCallback((e: ReactPointerEvent<HTMLElement>) => {
    if (latestRef.current.disabled || e.button !== 0 || sessionRef.current) {
      pressedRef.current = null
      return
    }
    const target = e.target as HTMLElement | null
    const itemEl = target?.closest<HTMLElement>('[data-sortable-id]')
    if (!itemEl) {
      pressedRef.current = null
      return
    }
    const id = itemEl.dataset.sortableId
    const handleEl = target?.closest<HTMLElement>('[data-drag-handle]')
    const fromHandle = Boolean(handleEl && itemEl.contains(handleEl))
    if (!id || (latestRef.current.handleOnly && !fromHandle) || (!fromHandle && target?.closest(INTERACTIVE_SELECTOR))) {
      pressedRef.current = null
      return
    }

    const rect = itemEl.getBoundingClientRect()
    pressedRef.current = {
      id,
      offsetX: e.clientX - rect.left,
      offsetY: e.clientY - rect.top,
      width: rect.width,
      height: rect.height,
    }

    const pointerId = e.pointerId
    const startX = e.clientX
    const startY = e.clientY
    let started = false
    let lockedUserSelect = false
    const prevUserSelect = document.body.style.userSelect

    const cleanup = () => {
      window.removeEventListener('pointermove', onPointerMove)
      window.removeEventListener('pointerup', onPointerUp)
      window.removeEventListener('pointercancel', onPointerCancel)
      window.removeEventListener('blur', onWindowBlur)
      if (lockedUserSelect) {
        document.body.style.userSelect = prevUserSelect
        lockedUserSelect = false
      }
      if (cleanupDragListenersRef.current === cleanup) {
        cleanupDragListenersRef.current = null
      }
    }

    const onPointerMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return

      if (!started) {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) < DRAG_THRESHOLD_PX) {
          return
        }
        const pressed = pressedRef.current
        if (!pressed || latestRef.current.disabled) {
          pressedRef.current = null
          cleanup()
          return
        }
        const { items: curItems, getId: curGetId } = latestRef.current
        const draggedItem = curItems.find(item => curGetId(item) === pressed.id)
        if (!draggedItem) {
          pressedRef.current = null
          cleanup()
          return
        }

        started = true
        lockedUserSelect = true
        document.body.style.userSelect = 'none'
        document.body.style.cursor = 'grabbing'

        const initialIds = curItems.map(curGetId)
        const s = {
          id: pressed.id,
          offsetX: pressed.offsetX,
          offsetY: pressed.offsetY,
          currentX: ev.clientX,
          currentY: ev.clientY,
          initialIds,
          draftIds: initialIds.slice(),
          blockedReason: null as string | null,
          blockedTargetId: null as string | null,
          lastSwapAt: 0,
          lastSwapPair: '',
          autoScrollRaf: null as number | null,
          cancel: cleanup,
        }
        sessionRef.current = s
        setDraftIds(s.draftIds)
        setActiveDrag({
          id: pressed.id,
          item: draggedItem,
          width: pressed.width,
          height: pressed.height,
          blockedReason: null,
          blockedTargetId: null,
        })

        const tickAutoScroll = () => {
          const cur = sessionRef.current
          if (!cur) return
          const scroller = latestRef.current.scrollContainerRef?.current
          if (scroller) {
            const scrollerRect = scroller.getBoundingClientRect()
            const edge = 56
            let delta = 0
            if (cur.currentY < scrollerRect.top + edge) {
              delta = -Math.ceil(((scrollerRect.top + edge - cur.currentY) / edge) * 12)
            } else if (cur.currentY > scrollerRect.bottom - edge) {
              delta = Math.ceil(((cur.currentY - (scrollerRect.bottom - edge)) / edge) * 12)
            }
            if (delta !== 0) {
              scroller.scrollTop += delta
              evaluateHitAndSwap(cur.currentX, cur.currentY)
            }
          }
          cur.autoScrollRaf = window.requestAnimationFrame(tickAutoScroll)
        }

        if (latestRef.current.scrollContainerRef?.current) {
          s.autoScrollRaf = window.requestAnimationFrame(tickAutoScroll)
        }
      }

      const s = sessionRef.current
      if (!s) return

      s.currentX = ev.clientX
      s.currentY = ev.clientY

      if (overlayRef.current) {
        overlayRef.current.style.transform = `translate3d(${s.currentX - s.offsetX}px, ${s.currentY - s.offsetY}px, 0)`
      }
      evaluateHitAndSwap(s.currentX, s.currentY)
    }

    const onPointerUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return
      cleanup()
      if (started) {
        finishSession(true)
      } else {
        pressedRef.current = null
      }
    }

    const onPointerCancel = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return
      cleanup()
      if (started) {
        finishSession(false)
      } else {
        pressedRef.current = null
      }
    }

    const onWindowBlur = () => {
      cleanup()
      if (started) {
        finishSession(false)
      } else {
        pressedRef.current = null
      }
    }

    cleanupDragListenersRef.current?.()
    cleanupDragListenersRef.current = cleanup
    window.addEventListener('pointermove', onPointerMove)
    window.addEventListener('pointerup', onPointerUp)
    window.addEventListener('pointercancel', onPointerCancel)
    window.addEventListener('blur', onWindowBlur)
  }, [evaluateHitAndSwap, finishSession])

  const wasJustDragging = useCallback(() => Date.now() - justDraggedAtRef.current < 220, [])

  return {
    orderedItems,
    activeDrag,
    isDragging: activeDrag !== null,
    containerProps: {
      ref: registerContainer,
      onPointerDownCapture: onContainerPointerDownCapture,
    },
    registerOverlay,
    registerItem,
    wasJustDragging,
  }
}
