import { useEffect, useMemo, useRef, useState } from 'react'
import { defaultRangeExtractor, useVirtualizer } from '@tanstack/react-virtual'
import { highlightLines } from '../lib/highlight'
import type { Token } from '../lib/highlight'

const MAX_HIGHLIGHT_BYTES = 400_000
const MAX_HIGHLIGHT_LINES = 5000

export function useHighlighted(text: string, path: string): Token[][] {
  const plain = useMemo(() => text.split('\n').map((line) => [{ content: line }]), [text])
  const [state, setState] = useState<{ path: string; text: string; lines: Token[][] } | null>(null)
  const allowed = text.length <= MAX_HIGHLIGHT_BYTES && plain.length <= MAX_HIGHLIGHT_LINES
  useEffect(() => {
    if (!allowed) return
    let live = true
    void highlightLines(text, path).then((lines) => live && setState({ path, text, lines }))
    return () => {
      live = false
    }
  }, [text, path, allowed])
  return state && state.path === path && state.text === text ? state.lines : plain
}

export function TokenLine({ tokens }: { tokens: Token[] }) {
  return (
    <>
      {tokens.map((t, i) =>
        t.style ? (
          <span key={i} className="tok" style={t.style}>
            {t.content}
          </span>
        ) : (
          <span key={i}>{t.content}</span>
        ),
      )}
    </>
  )
}

export function CodeView({ text, path }: { text: string; path: string }) {
  const lines = useHighlighted(text, path)
  // a trailing newline yields one empty last element; do not show it as a line
  const count = lines.length > 1 && lines[lines.length - 1].every((t) => t.content === '') ? lines.length - 1 : lines.length

  const viewport = useRef<HTMLDivElement>(null)
  const [selected, setSelected] = useState<number>()
  const large = count > 500
  const virtual = useVirtualizer({
    count,
    getScrollElement: () => viewport.current,
    estimateSize: () => 22,
    enabled: large,
    overscan: 16,
    rangeExtractor: (range) => {
      const visible = defaultRangeExtractor(range)
      if (selected === undefined || visible.includes(selected)) return visible
      return [...visible, selected].sort((a, b) => a - b)
    },
  })

  useEffect(() => {
    function reveal() {
      const line = Number(/^#L(\d+)$/.exec(window.location.hash)?.[1]) - 1
      if (!Number.isInteger(line) || line < 0 || line >= count) {
        setSelected(undefined)
        return
      }
      setSelected(line)
      if (large) requestAnimationFrame(() => virtual.scrollToIndex(line, { align: 'center' }))
      else document.getElementById(`L${line + 1}`)?.scrollIntoView({ block: 'nearest' })
    }
    reveal()
    window.addEventListener('hashchange', reveal)
    return () => window.removeEventListener('hashchange', reveal)
  }, [text, count, large, virtual])

  const row = (i: number) => (
    <tr key={i} id={`L${i + 1}`} aria-rowindex={i + 1} className={selected === i ? 'hl' : undefined}>
      <td className="ln">
        <a href={`#L${i + 1}`} aria-label={`Line ${i + 1}`} className="text-muted hover:text-fg hover:no-underline">{i + 1}</a>
      </td>
      <td className="src"><TokenLine tokens={lines[i]} /></td>
    </tr>
  )

  let bottom = 0
  const rendered = large ? virtual.getVirtualItems().map((item) => {
    const gap = item.start - bottom
    bottom = item.end
    return [
      gap > 0 && <tr key={`before-${item.index}`} aria-hidden><td colSpan={2} style={{ height: gap }} /></tr>,
      row(item.index),
    ]
  }) : lines.slice(0, count).map((_, i) => row(i))

  return (
    <div ref={viewport} className={`overflow-auto ${large ? 'max-h-[70vh]' : ''}`} tabIndex={0} aria-label="Source code">
      <table className="code" aria-rowcount={count}>
        <tbody>
          {rendered}
          {large && <tr aria-hidden><td colSpan={2} style={{ height: virtual.getTotalSize() - bottom }} /></tr>}
        </tbody>
      </table>
    </div>
  )
}
