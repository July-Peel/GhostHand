/** Cubic Bézier droplet trajectories with tangent velocity stretch (Stage 2 B03). */

import type { AnchorRect } from './layout'

export type DropletTrajectory = {
  key: string
  platform: string
  label: string
  color: string
  isPrimary: boolean
  delayMs: number
  durationMs: number
  startX: number
  startY: number
  startSize: number
  ctrl1X: number
  ctrl1Y: number
  ctrl2X: number
  ctrl2Y: number
  endX: number
  endY: number
  endSize: number
}

export type DropletPose = {
  key: string
  platform: string
  label: string
  color: string
  x: number
  y: number
  size: number
  scaleX: number
  scaleY: number
  angleDeg: number
  iconTiltDeg: number
  opacity: number
}

function clamp01(v: number): number {
  return v < 0 ? 0 : v > 1 ? 1 : v
}

function easeInOutCubic(t: number): number {
  return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2
}

/** Build staggered cubic Bézier trajectories converging near left rail midpoint (or scattering back). */
export function buildTrajectories(
  from: Map<string, AnchorRect>,
  to: Map<string, AnchorRect>,
  direction: 'collapse' | 'expand',
  primaryKey: string | null,
  viewportHeight: number,
): DropletTrajectory[] {
  const list: DropletTrajectory[] = []
  const convergeX = 76
  const convergeY = Math.max(120, Math.min(viewportHeight - 120, viewportHeight * 0.44))

  let idx = 0
  for (const [key, start] of from.entries()) {
    const end = to.get(key)
    if (!end) continue
    const isPrimary = key === primaryKey
    const startCx = start.x + start.width / 2
    const startCy = start.y + start.height / 2
    const endCx = end.x + end.width / 2
    const endCy = end.y + end.height / 2
    const stagger = Math.min(100, (start.colHint * 16 + idx * 12))
    const delayMs = isPrimary ? 0 : stagger
    const durationMs = direction === 'collapse' ? 540 : 500
    const arcOffset = ((idx % 3) - 1) * 34

    const ctrl1X = direction === 'collapse'
      ? startCx - Math.abs(startCx - convergeX) * 0.35
      : startCx + (endCx - startCx) * 0.25 + 48
    const ctrl1Y = direction === 'collapse'
      ? startCy + (convergeY - startCy) * 0.35 + arcOffset
      : convergeY + arcOffset

    const ctrl2X = direction === 'collapse'
      ? convergeX + (isPrimary ? -8 : 14)
      : endCx - (endCx - startCx) * 0.22
    const ctrl2Y = direction === 'collapse'
      ? convergeY + (endCy - convergeY) * 0.45
      : endCy - arcOffset * 0.6

    list.push({
      key,
      platform: start.platform,
      label: start.label,
      color: start.color,
      isPrimary,
      delayMs,
      durationMs,
      startX: startCx,
      startY: startCy,
      startSize: Math.max(start.width, start.height),
      ctrl1X,
      ctrl1Y,
      ctrl2X,
      ctrl2Y,
      endX: endCx,
      endY: endCy,
      endSize: Math.max(end.width, end.height),
    })
    idx += 1
  }
  return list
}

/** Sample a droplet's position, tangent stretch (capped 10-18%), and subtle icon tilt at elapsed ms. */
export function sampleTrajectory(traj: DropletTrajectory, elapsedMs: number): DropletPose {
  const rawT = clamp01((elapsedMs - traj.delayMs) / traj.durationMs)
  const t = easeInOutCubic(rawT)
  const u = 1 - t

  const x = u * u * u * traj.startX +
    3 * u * u * t * traj.ctrl1X +
    3 * u * t * t * traj.ctrl2X +
    t * t * t * traj.endX
  const y = u * u * u * traj.startY +
    3 * u * u * t * traj.ctrl1Y +
    3 * u * t * t * traj.ctrl2Y +
    t * t * t * traj.endY

  // First derivative for velocity tangent
  const dx = 3 * u * u * (traj.ctrl1X - traj.startX) +
    6 * u * t * (traj.ctrl2X - traj.ctrl1X) +
    3 * t * t * (traj.endX - traj.ctrl2X)
  const dy = 3 * u * u * (traj.ctrl1Y - traj.startY) +
    6 * u * t * (traj.ctrl2Y - traj.ctrl1Y) +
    3 * t * t * (traj.endY - traj.ctrl2Y)

  const speed = Math.hypot(dx, dy)
  const bell = Math.sin(rawT * Math.PI) // 0 at ends, 1 at mid-flight
  const stretch = Math.min(0.18, (speed / 1600) * 0.16 * bell)
  const angleRad = speed > 1 ? Math.atan2(dy, dx) : 0
  const angleDeg = (angleRad * 180) / Math.PI
  // Keep icon upright; slight playful lean <= 8 deg
  const iconTiltDeg = Math.max(-8, Math.min(8, (dx / 1200) * 8 * bell))

  const size = traj.startSize + (traj.endSize - traj.startSize) * t
  return {
    key: traj.key,
    platform: traj.platform,
    label: traj.label,
    color: traj.color,
    x,
    y,
    size,
    scaleX: 1 + stretch,
    scaleY: 1 - stretch * 0.58,
    angleDeg,
    iconTiltDeg,
    opacity: 1,
  }
}
