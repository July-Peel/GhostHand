import { useEffect, useRef } from 'react'
import type { ReactNode } from 'react'
import { registerAnchor } from './layout'
import { useMotionCoordinator } from './coordinator'

export function SharedIcon({
  anchorKey,
  platform,
  label,
  color,
  className,
  children,
}: {
  anchorKey: string
  platform: string
  label: string
  color: string
  className?: string
  children: ReactNode
}) {
  const ref = useRef<HTMLSpanElement>(null)
  const hidden = useMotionCoordinator(state => state.hiddenKeys.has(anchorKey))

  useEffect(() => {
    const node = ref.current
    if (!node) return
    return registerAnchor(anchorKey, node, { platform, label, color })
  }, [anchorKey, platform, label, color])

  return (
    <span
      ref={ref}
      className={className}
      data-anchor-key={anchorKey}
      data-liquid-hidden={hidden ? 'true' : undefined}
    >
      {children}
    </span>
  )
}
