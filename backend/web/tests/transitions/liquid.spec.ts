/**
 * B-T04: Shared liquid droplet trajectory bounds & cancellation guarantees.
 */
import assert from 'node:assert/strict'
import { buildTrajectories, sampleTrajectory } from '../../src/motion/trajectories'
import type { AnchorRect } from '../../src/motion/layout'

export function runLiquidTransitionTests() {
  const from = new Map<string, AnchorRect>([
    ['device/a', { key: 'device/a', x: 320, y: 180, width: 36, height: 36, colHint: 1, color: '#1d4ed8', platform: 'windows', label: 'A' }],
    ['device/b', { key: 'device/b', x: 640, y: 180, width: 36, height: 36, colHint: 2, color: '#047857', platform: 'android', label: 'B' }],
  ])
  const to = new Map<string, AnchorRect>([
    ['device/a', { key: 'device/a', x: 16, y: 120, width: 34, height: 34, colHint: 0, color: '#1d4ed8', platform: 'windows', label: 'A' }],
    ['device/b', { key: 'device/b', x: 16, y: 180, width: 34, height: 34, colHint: 0, color: '#047857', platform: 'android', label: 'B' }],
  ])

  const trajectories = buildTrajectories(from, to, 'collapse', 'device/a', 900)
  assert.equal(trajectories.length, 2)
  assert.equal(trajectories[0].delayMs, 0)
  assert.ok(trajectories[1].delayMs <= 100)

  const mid = sampleTrajectory(trajectories[0], trajectories[0].durationMs / 2)
  assert.ok(mid.scaleX <= 1.18, 'stretch must stay <= 18%')
  assert.ok(Math.abs(mid.iconTiltDeg) <= 8, 'icon tilt must remain upright <= 8deg')

  const end = sampleTrajectory(trajectories[0], trajectories[0].durationMs + 50)
  assert.equal(Math.round(end.x), Math.round(to.get('device/a')!.x + 17))
  assert.equal(Math.round(end.y), Math.round(to.get('device/a')!.y + 17))
}
