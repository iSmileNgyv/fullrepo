import { useEffect, useState } from 'react'
import { highlightLines } from '../lib/highlight'
import type { Token } from '../lib/highlight'

const MAX_HIGHLIGHT_BYTES = 400_000
const MAX_HIGHLIGHT_LINES = 5000

export function useHighlighted(text: string, path: string): Token[][] {
  const plain = text.split('\n').map((line) => [{ content: line }])
  const [state, setState] = useState<{ key: string; lines: Token[][] } | null>(null)
  const key = `${path}\0${text.length}`
  const allowed = text.length <= MAX_HIGHLIGHT_BYTES && plain.length <= MAX_HIGHLIGHT_LINES
  useEffect(() => {
    if (!allowed) return
    let live = true
    void highlightLines(text, path).then((lines) => live && setState({ key, lines }))
    return () => {
      live = false
    }
  }, [text, path, key, allowed])
  return state && state.key === key ? state.lines : plain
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

  useEffect(() => {
    if (window.location.hash) document.getElementById(window.location.hash.slice(1))?.scrollIntoView()
  }, [text])

  return (
    <div className="overflow-x-auto">
      <table className="code">
        <tbody>
          {lines.slice(0, count).map((line, i) => (
            <tr key={i} id={`L${i + 1}`}>
              <td className="ln">
                <a href={`#L${i + 1}`} className="text-muted hover:text-fg hover:no-underline">
                  {i + 1}
                </a>
              </td>
              <td className="src">
                <TokenLine tokens={line} />
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
