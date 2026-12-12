'use client'

import { useSyncExternalStore } from 'react'
import type { ReactNode } from 'react'
import { Group, Panel, Separator } from 'react-resizable-panels'

const desktop = '(min-width: 1024px)'
function subscribe(callback: () => void) {
  const query = window.matchMedia(desktop)
  query.addEventListener('change', callback)
  return () => query.removeEventListener('change', callback)
}

/** Stack panes in document order on smaller viewports. */
export function SplitView({ aside, children, label, side = 'start', narrowAside, size = '25%', className = '' }: {
  aside: ReactNode
  children: ReactNode
  label: string
  side?: 'start' | 'end'
  narrowAside?: ReactNode
  size?: string
  className?: string
}) {
  const wide = useSyncExternalStore(subscribe, () => window.matchMedia(desktop).matches, () => false)
  if (!wide) {
    const panel = <div className={side === 'start' ? 'border-b border-line' : 'border-t border-line'}>{narrowAside ?? aside}</div>
    return <div>{side === 'start' && panel}{children}{side === 'end' && panel}</div>
  }

  const secondary = <Panel key="secondary" defaultSize={size} minSize="160px" maxSize="50%" groupResizeBehavior="preserve-pixel-size">{aside}</Panel>
  const primary = <Panel key="main" minSize="230px">{children}</Panel>

  return (
    <Group orientation="horizontal" className={className}>
      {side === 'start' ? secondary : primary}
      <Separator className="resize-handle self-stretch" aria-label={label} />
      {side === 'start' ? primary : secondary}
    </Group>
  )
}
