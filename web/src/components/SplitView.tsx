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

/** Keep both panes accessible in document order on narrow screens. */
export function SplitView({ aside, children, label }: { aside: ReactNode; children: ReactNode; label: string }) {
  const wide = useSyncExternalStore(subscribe, () => window.matchMedia(desktop).matches, () => false)
  if (!wide) return <div><div className="border-b border-line">{aside}</div>{children}</div>
  return (
    <Group orientation="horizontal" className="items-start">
      <Panel defaultSize="25%" minSize="170px" maxSize="52%">
        {aside}
      </Panel>
      <Separator className="resize-handle self-stretch" aria-label={label} />
      <Panel minSize="260px">{children}</Panel>
    </Group>
  )
}
