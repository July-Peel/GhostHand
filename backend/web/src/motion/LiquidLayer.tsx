import { useEffect } from 'react'
import { Bot, Monitor, Server, Settings, Smartphone } from 'lucide-react'
import { cancelLiquidTransition, useMotionCoordinator } from './coordinator'

function platformGlyph(platform: string) {
  switch (platform) {
    case 'windows': return Monitor
    case 'android': return Smartphone
    case 'linux': return Server
    case 'settings': return Settings
    default: return Bot
  }
}

/** Shared non-interactive liquid transition overlay (Stage 2 B03 #5).
 * Applies SVG gooey blur + alpha threshold ONLY to the backing droplet plane,
 * while rendering crisp icons independently on top so icons never blur or spin. */
export function LiquidLayer() {
  const active = useMotionCoordinator(state => state.active)
  const poses = useMotionCoordinator(state => state.poses)

  useEffect(() => {
    const onResize = () => cancelLiquidTransition()
    window.addEventListener('resize', onResize)
    return () => {
      window.removeEventListener('resize', onResize)
      cancelLiquidTransition()
    }
  }, [])

  if (!active || poses.length === 0) return null

  return (
    <div className="liquid-layer" aria-hidden="true">
      <svg className="liquid-svg-defs" width="0" height="0" focusable="false">
        <defs>
          <filter id="gh-liquid-goo">
            <feGaussianBlur in="SourceGraphic" stdDeviation="8" result="blur" />
            <feColorMatrix
              in="blur"
              mode="matrix"
              values="1 0 0 0 0  0 1 0 0 0  0 0 1 0 0  0 0 0 22 -9"
              result="goo"
            />
          </filter>
        </defs>
      </svg>

      {/* Plane 1: Gooey merged liquid backing droplets */}
      <div className="liquid-plane-goo">
        {poses.map(pose => (
          <div
            key={pose.key}
            className="liquid-droplet-body"
            style={{
              width: `${pose.size}px`,
              height: `${pose.size}px`,
              background: pose.color,
              transform: `translate3d(${pose.x - pose.size / 2}px, ${pose.y - pose.size / 2}px, 0) rotate(${pose.angleDeg.toFixed(1)}deg) scale(${pose.scaleX.toFixed(3)}, ${pose.scaleY.toFixed(3)})`,
            }}
          />
        ))}
      </div>

      {/* Plane 2: Crisp unblurred icons */}
      <div className="liquid-plane-icons">
        {poses.map(pose => {
          const Icon = platformGlyph(pose.platform)
          return (
            <div
              key={pose.key}
              className="liquid-droplet-icon"
              style={{
                width: `${pose.size}px`,
                height: `${pose.size}px`,
                transform: `translate3d(${pose.x - pose.size / 2}px, ${pose.y - pose.size / 2}px, 0) rotate(${pose.iconTiltDeg.toFixed(1)}deg)`,
              }}
            >
              <Icon size={18} aria-hidden="true" />
            </div>
          )
        })}
      </div>
    </div>
  )
}
