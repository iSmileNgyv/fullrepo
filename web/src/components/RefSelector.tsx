import { useEffect, useRef, useState } from 'react'
import { Check, ChevronDown, GitBranch, Tag } from 'lucide-react'
import type { Refs } from '../lib/api'
import { shortId } from '../lib/format'
import { input } from './ui'

export function RefSelector({
  refs,
  current,
  onSelect,
}: {
  refs: Refs | undefined
  current: string
  onSelect: (ref: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [tab, setTab] = useState<'branches' | 'tags'>('branches')
  const [filter, setFilter] = useState('')
  const box = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!open) return
    const close = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) setOpen(false)
    }
    const esc = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false)
    document.addEventListener('mousedown', close)
    document.addEventListener('keydown', esc)
    return () => {
      document.removeEventListener('mousedown', close)
      document.removeEventListener('keydown', esc)
    }
  }, [open])

  const branches = Object.keys(refs?.branches ?? {}).sort()
  const tags = Object.keys(refs?.tags ?? {}).sort()
  const isTag = tags.includes(current) && !branches.includes(current)
  const names = (tab === 'branches' ? branches : tags).filter((n) =>
    n.toLowerCase().includes(filter.toLowerCase()),
  )
  const isCommit = !branches.includes(current) && !tags.includes(current) && /^[0-9a-f]{12,}$/.test(current)

  return (
    <div className="relative" ref={box}>
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="inline-flex max-w-[260px] items-center gap-1.5 rounded-md border border-line bg-subtle px-3 py-1 text-sm font-medium hover:bg-inset"
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        {isTag ? <Tag className="h-4 w-4 shrink-0" /> : <GitBranch className="h-4 w-4 shrink-0" />}
        <span className="truncate">{isCommit ? shortId(current) : current}</span>
        <ChevronDown className="h-3.5 w-3.5 shrink-0 text-muted" />
      </button>
      {open && (
        <div className="absolute left-0 z-30 mt-1 w-72 max-w-[85vw] rounded-md border border-line bg-canvas shadow-lg">
          <div className="border-b border-line p-2">
            <input
              autoFocus
              className={input}
              placeholder="Filter…"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              aria-label="Filter refs"
            />
          </div>
          <div className="flex border-b border-line text-sm">
            {(['branches', 'tags'] as const).map((t) => (
              <button
                key={t}
                type="button"
                onClick={() => setTab(t)}
                className={`flex-1 px-3 py-1.5 capitalize ${
                  tab === t ? 'border-b-2 border-accent font-semibold' : 'text-muted'
                }`}
              >
                {t}
              </button>
            ))}
          </div>
          <ul className="max-h-64 overflow-auto py-1" role="listbox">
            {names.length === 0 && <li className="px-3 py-2 text-sm text-muted">Nothing found</li>}
            {names.map((n) => (
              <li key={n}>
                <button
                  type="button"
                  role="option"
                  aria-selected={n === current}
                  onClick={() => {
                    setOpen(false)
                    onSelect(n)
                  }}
                  className="flex w-full items-center gap-2 px-3 py-1 text-left text-sm hover:bg-subtle"
                >
                  <Check className={`h-3.5 w-3.5 shrink-0 ${n === current ? '' : 'invisible'}`} />
                  <span className="truncate">{n}</span>
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  )
}
