import { useMemo, useState } from 'react'
import { ChevronDown, ChevronRight, Columns2, Rows2 } from 'lucide-react'
import type { Diff, FileDiff } from '../lib/api'
import { useHighlighted, TokenLine } from './CodeView'
import { Badge, Box } from './ui'

type Kind = 'ctx' | 'add' | 'del'
interface Row {
  kind: Kind
  oldNo: number | null
  newNo: number | null
  text: string
}

const CONTEXT = 3
const AUTO_COLLAPSE_ROWS = 4000

export function parsePatch(patch: string): Row[] {
  const lines = patch.split('\n')
  if (lines.length && lines[lines.length - 1] === '') lines.pop()
  const rows: Row[] = []
  let o = 1
  let n = 1
  for (const line of lines) {
    const c = line[0]
    const text = line.slice(1)
    if (c === '+') rows.push({ kind: 'add', oldNo: null, newNo: n++, text })
    else if (c === '-') rows.push({ kind: 'del', oldNo: o++, newNo: null, text })
    else rows.push({ kind: 'ctx', oldNo: o++, newNo: n++, text: c === ' ' ? text : line })
  }
  return rows
}

type Item = { type: 'row'; row: Row } | { type: 'gap'; from: number; to: number }

/** Hide unchanged runs longer than the context window; `open` holds expanded gap starts. */
function withGaps(rows: Row[], open: Set<number>): Item[] {
  const keep = new Array<boolean>(rows.length).fill(false)
  rows.forEach((r, i) => {
    if (r.kind !== 'ctx') for (let k = Math.max(0, i - CONTEXT); k <= Math.min(rows.length - 1, i + CONTEXT); k++) keep[k] = true
  })
  const items: Item[] = []
  let i = 0
  while (i < rows.length) {
    if (keep[i] || open.has(i)) {
      items.push({ type: 'row', row: rows[i] })
      i++
      continue
    }
    let j = i
    while (j < rows.length && !keep[j]) j++
    if (j - i <= 2) for (let k = i; k < j; k++) items.push({ type: 'row', row: rows[k] })
    else items.push({ type: 'gap', from: i, to: j })
    i = j
  }
  return items
}

interface Pair {
  left: Row | null
  right: Row | null
}

function pairRows(items: Item[]): (Pair | { gap: Item & { type: 'gap' } })[] {
  const out: (Pair | { gap: Item & { type: 'gap' } })[] = []
  let dels: Row[] = []
  let adds: Row[] = []
  const flush = () => {
    const n = Math.max(dels.length, adds.length)
    for (let k = 0; k < n; k++) out.push({ left: dels[k] ?? null, right: adds[k] ?? null })
    dels = []
    adds = []
  }
  for (const it of items) {
    if (it.type === 'gap') {
      flush()
      out.push({ gap: it })
    } else if (it.row.kind === 'del') dels.push(it.row)
    else if (it.row.kind === 'add') adds.push(it.row)
    else {
      flush()
      out.push({ left: it.row, right: it.row })
    }
  }
  flush()
  return out
}

function fileName(f: FileDiff): string {
  return f.newPath ?? f.oldPath ?? '(unknown)'
}

const changeTone = { ADDED: 'good', DELETED: 'bad', MODIFIED: 'accent', RENAMED: 'warn', COPIED: 'warn' } as const

export function fileAnchor(f: FileDiff): string {
  return 'diff-' + fileName(f).replace(/[^A-Za-z0-9_-]/g, '_')
}

function FilePatch({ file, split }: { file: FileDiff; split: boolean }) {
  const name = fileName(file)
  const rows = useMemo(() => (file.patch ? parsePatch(file.patch) : []), [file.patch])
  const [collapsed, setCollapsed] = useState(rows.length > AUTO_COLLAPSE_ROWS)
  const [open, setOpen] = useState<Set<number>>(new Set())
  const items = useMemo(() => withGaps(rows, open), [rows, open])
  // highlight old/new sides separately so tokens match their line numbers
  const oldText = rows.filter((r) => r.kind !== 'add').map((r) => r.text).join('\n')
  const newText = rows.filter((r) => r.kind !== 'del').map((r) => r.text).join('\n')
  const oldTok = useHighlighted(oldText, file.oldPath ?? name)
  const newTok = useHighlighted(newText, name)
  const tokenFor = (r: Row) => (r.kind === 'del' ? oldTok[(r.oldNo ?? 1) - 1] : newTok[(r.newNo ?? 1) - 1])
  const expand = (g: { from: number; to: number }) =>
    setOpen((s) => {
      const next = new Set(s)
      for (let k = g.from; k < g.to; k++) next.add(k)
      return next
    })

  const gapRow = (g: { from: number; to: number }, cols: number) => (
    <tr key={`g${g.from}`} className="diff-gap">
      <td colSpan={cols} className="px-3 py-0.5 text-xs">
        <button type="button" className="text-accent hover:underline" onClick={() => expand(g)}>
          Show {g.to - g.from} unchanged lines
        </button>
      </td>
    </tr>
  )

  let content
  if (collapsed) content = null
  else if (file.binary) content = <div className="p-4 text-sm text-muted">Binary file not shown.</div>
  else if (file.patch === null) content = <div className="p-4 text-sm text-muted">No preview available.</div>
  else if (rows.length === 0) content = <div className="p-4 text-sm text-muted">No content changes.</div>
  else if (!split) {
    content = (
      <div className="overflow-x-auto">
        <table className="code">
          <tbody>
            {items.map((it) =>
              it.type === 'gap' ? (
                gapRow(it, 4)
              ) : (
                <tr key={`${it.row.oldNo}-${it.row.newNo}`} className={it.row.kind === 'add' ? 'diff-add' : it.row.kind === 'del' ? 'diff-del' : ''}>
                  <td className="ln">{it.row.oldNo}</td>
                  <td className="ln">{it.row.newNo}</td>
                  <td className="w-4 select-none px-1 text-muted">{it.row.kind === 'add' ? '+' : it.row.kind === 'del' ? '-' : ''}</td>
                  <td className="src">
                    <TokenLine tokens={tokenFor(it.row) ?? [{ content: it.row.text }]} />
                  </td>
                </tr>
              ),
            )}
          </tbody>
        </table>
      </div>
    )
  } else {
    const pairs = pairRows(items)
    const side = (r: Row | null, no: number | null, cls: string) => (
      <>
        <td className={`ln ${r ? '' : 'diff-gap'}`}>{r ? no : ''}</td>
        <td className={`src w-1/2 ${r ? cls : 'diff-gap'}`}>{r && <TokenLine tokens={tokenFor(r) ?? [{ content: r.text }]} />}</td>
      </>
    )
    content = (
      <div className="overflow-x-auto">
        <table className="code table-fixed" style={{ minWidth: 720 }}>
          <tbody>
            {pairs.map((p, i) =>
              'gap' in p ? (
                gapRow(p.gap, 4)
              ) : (
                <tr key={i}>
                  {side(p.left, p.left?.oldNo ?? null, p.left?.kind === 'del' ? 'diff-del' : '')}
                  {side(p.right, p.right?.newNo ?? null, p.right?.kind === 'add' ? 'diff-add' : '')}
                </tr>
              ),
            )}
          </tbody>
        </table>
      </div>
    )
  }

  return (
    <Box
      className="mb-4 scroll-mt-4"
      title={
        <button type="button" className="flex min-w-0 items-center gap-2 text-left" onClick={() => setCollapsed((c) => !c)} aria-expanded={!collapsed}>
          {collapsed ? <ChevronRight className="h-4 w-4 shrink-0" /> : <ChevronDown className="h-4 w-4 shrink-0" />}
          <span id={fileAnchor(file)} className="truncate font-mono text-xs">
            {file.oldPath && file.newPath && file.oldPath !== file.newPath ? `${file.oldPath} → ${file.newPath}` : name}
          </span>
        </button>
      }
      right={
        <>
          <Badge tone={changeTone[file.changeType]}>{file.changeType.toLowerCase()}</Badge>
          {file.linesAdded != null && <span className="text-xs text-good">+{file.linesAdded}</span>}
          {file.linesDeleted != null && <span className="text-xs text-bad">-{file.linesDeleted}</span>}
        </>
      }
    >
      {collapsed && rows.length > AUTO_COLLAPSE_ROWS && <div className="p-3 text-sm text-muted">Large diff ({rows.length} lines) hidden. Click the file name to show it.</div>}
      {content}
    </Box>
  )
}

function useSplitPref(): [boolean, (v: boolean) => void] {
  const [split, setSplit] = useState(() => {
    try {
      return localStorage.getItem('fullrepo-diff-mode') === 'split'
    } catch {
      return false
    }
  })
  return [
    split,
    (v) => {
      setSplit(v)
      try {
        localStorage.setItem('fullrepo-diff-mode', v ? 'split' : 'unified')
      } catch {
        /* storage unavailable */
      }
    },
  ]
}

export function DiffView({ diff }: { diff: Diff }) {
  const [split, setSplit] = useSplitPref()
  const s = diff.stats
  const seg = (active: boolean) => `inline-flex items-center gap-1 px-2.5 py-1 text-sm ${active ? 'bg-accent-soft font-semibold text-accent' : 'bg-subtle text-fg hover:bg-inset'}`
  return (
    <div>
      <div className="mb-3 flex flex-wrap items-center gap-3 text-sm">
        <span>
          Showing <strong>{s.filesChanged}</strong> changed file{s.filesChanged === 1 ? '' : 's'} with{' '}
          <strong className="text-good">{s.totalLinesAdded} additions</strong> and{' '}
          <strong className="text-bad">{s.totalLinesDeleted} deletions</strong>
        </span>
        <span className="flex-1" />
        <div className="inline-flex overflow-hidden rounded-md border border-line" role="group" aria-label="Diff view">
          <button type="button" className={seg(!split)} onClick={() => setSplit(false)} aria-pressed={!split}>
            <Rows2 className="h-4 w-4" aria-hidden /> Unified
          </button>
          <button type="button" className={`${seg(split)} border-l border-line`} onClick={() => setSplit(true)} aria-pressed={split}>
            <Columns2 className="h-4 w-4" aria-hidden /> Split
          </button>
        </div>
      </div>
      {diff.files.length === 0 ? (
        <Box>
          <div className="p-6 text-center text-muted">No changes.</div>
        </Box>
      ) : (
        <div className="lg:flex lg:items-start lg:gap-4">
          <nav className="mb-4 lg:sticky lg:top-4 lg:mb-0 lg:max-h-[calc(100vh-2rem)] lg:w-64 lg:shrink-0 lg:overflow-auto" aria-label="Changed files">
            <Box title="Files changed">
              <ul className="max-h-60 divide-y divide-line overflow-auto text-xs lg:max-h-none">
                {diff.files.map((f) => (
                  <li key={fileAnchor(f)}>
                    <a href={`#${fileAnchor(f)}`} className="flex items-center gap-2 px-3 py-1.5 text-fg hover:bg-subtle hover:no-underline" onClick={(e) => { e.preventDefault(); document.getElementById(fileAnchor(f))?.scrollIntoView({ block: 'start' }) }}>
                      <span className={`h-2 w-2 shrink-0 rounded-full ${f.changeType === 'ADDED' ? 'bg-good' : f.changeType === 'DELETED' ? 'bg-bad' : 'bg-accent'}`} aria-hidden />
                      <span className="truncate font-mono" title={fileName(f)}>{fileName(f)}</span>
                    </a>
                  </li>
                ))}
              </ul>
            </Box>
          </nav>
          <div className="min-w-0 flex-1">
            {diff.files.map((f) => (
              <FilePatch key={fileAnchor(f)} file={f} split={split} />
            ))}
          </div>
        </div>
      )}
    </div>
  )
}
