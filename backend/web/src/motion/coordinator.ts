import { create } from 'zustand'
import { snapshotVisibleAnchors } from './layout'
import type { AnchorRect } from './layout'
import { shouldUseFullLiquidMotion } from './reduced'
import { buildTrajectories, sampleTrajectory } from './trajectories'
import type { DropletPose, DropletTrajectory } from './trajectories'

export type TransitionDirection = 'collapse' | 'expand' | 'panel'

type CoordinatorState = {
  active: boolean
  transitionId: number
  direction: TransitionDirection | null
  hiddenKeys: ReadonlySet<string>
  poses: DropletPose[]
  fadeFallback: boolean
}

export const useMotionCoordinator = create<CoordinatorState>(() => ({
  active: false,
  transitionId: 0,
  direction: null,
  hiddenKeys: new Set<string>(),
  poses: [],
  fadeFallback: false,
}))

let currentTransitionId = 0
let rafHandle: number | null = null
let fallbackTimer: number | null = null
let pendingFrom: {
  id: number
  direction: TransitionDirection
  primaryKey: string | null
  anchors: Map<string, AnchorRect>
} | null = null

export function cancelLiquidTransition() {
  currentTransitionId += 1
  if (rafHandle !== null) {
    cancelAnimationFrame(rafHandle)
    rafHandle = null
  }
  if (fallbackTimer !== null) {
    window.clearTimeout(fallbackTimer)
    fallbackTimer = null
  }
  pendingFrom = null
  useMotionCoordinator.setState({
    active: false,
    transitionId: currentTransitionId,
    direction: null,
    hiddenKeys: new Set<string>(),
    poses: [],
    fadeFallback: false,
  })
}

/** Step 1 (before route change): capture visible anchor rects synchronously. */
export function prepareLiquidTransition(
  direction: TransitionDirection,
  primaryKey: string | null,
): number {
  cancelLiquidTransition()
  const id = currentTransitionId
  if (direction === 'panel' || !shouldUseFullLiquidMotion()) {
    useMotionCoordinator.setState({
      active: false,
      transitionId: id,
      direction,
      hiddenKeys: new Set<string>(),
      poses: [],
      fadeFallback: true,
    })
    fallbackTimer = window.setTimeout(() => {
      if (currentTransitionId !== id) return
      useMotionCoordinator.setState({ fadeFallback: false, direction: null })
    }, 150)
    return id
  }
  const anchors = snapshotVisibleAnchors(primaryKey ?? undefined)
  pendingFrom = { id, direction, primaryKey, anchors }
  return id
}

/** Step 2 (after target route mounts in layout effect): measure destination rects and run rAF loop. */
export function commitLiquidTransition(onFinish?: () => void) {
  const pending = pendingFrom
  if (!pending) return
  pendingFrom = null
  const { id, direction, primaryKey, anchors: fromAnchors } = pending
  if (id !== currentTransitionId || (direction !== 'collapse' && direction !== 'expand')) {
    return
  }

  // Wait one frame for newly mounted target rail/grid layout to settle, then read rects cleanly.
  rafHandle = requestAnimationFrame(() => {
    if (id !== currentTransitionId) return
    const toAnchors = snapshotVisibleAnchors(primaryKey ?? undefined)
    const trajectories: DropletTrajectory[] = buildTrajectories(
      fromAnchors,
      toAnchors,
      direction,
      primaryKey,
      window.innerHeight,
    )
    if (trajectories.length === 0) {
      cancelLiquidTransition()
      onFinish?.()
      return
    }

    const hiddenKeys = new Set(trajectories.map(t => t.key))
    const totalDuration = Math.max(...trajectories.map(t => t.delayMs + t.durationMs))
    const startTs = performance.now()

    const step = (now: number) => {
      if (id !== currentTransitionId) return
      const elapsed = now - startTs
      const poses = trajectories.map(traj => sampleTrajectory(traj, elapsed))
      useMotionCoordinator.setState({
        active: true,
        transitionId: id,
        direction,
        hiddenKeys,
        poses,
        fadeFallback: false,
      })
      if (elapsed < totalDuration) {
        rafHandle = requestAnimationFrame(step)
      } else {
        rafHandle = null
        useMotionCoordinator.setState({
          active: false,
          direction: null,
          hiddenKeys: new Set<string>(),
          poses: [],
          fadeFallback: false,
        })
        onFinish?.()
      }
    }

    rafHandle = requestAnimationFrame(step)
  })
}
