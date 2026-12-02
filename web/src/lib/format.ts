/** Parse commit/LocalDateTime strings. Zone-less strings are treated as local time. */
export function parseDate(value: string | null | undefined): Date | null {
  if (!value) return null
  const d = new Date(value)
  return Number.isNaN(d.getTime()) ? null : d
}

const rtf = new Intl.RelativeTimeFormat('en', { numeric: 'auto' })

export function timeAgo(value: string | null | undefined): string {
  const d = parseDate(value)
  if (!d) return ''
  const seconds = Math.round((d.getTime() - Date.now()) / 1000)
  const abs = Math.abs(seconds)
  if (abs < 45) return 'just now'
  const units: [Intl.RelativeTimeFormatUnit, number][] = [
    ['year', 31536000],
    ['month', 2592000],
    ['week', 604800],
    ['day', 86400],
    ['hour', 3600],
    ['minute', 60],
  ]
  for (const [unit, size] of units) {
    if (abs >= size) return rtf.format(Math.round(seconds / size), unit)
  }
  return 'just now'
}

export function fullDate(value: string | null | undefined): string {
  const d = parseDate(value)
  return d ? d.toLocaleString() : (value ?? '')
}

const dayFormat = new Intl.DateTimeFormat('en', {
  year: 'numeric',
  month: 'short',
  day: 'numeric',
})

export function dayLabel(value: string | null | undefined): string {
  const d = parseDate(value)
  return d ? dayFormat.format(d) : 'Unknown date'
}

export function shortId(id: string | null | undefined): string {
  return id ? id.slice(0, 7) : ''
}

export function firstLine(message: string | null | undefined): string {
  return (message ?? '').split('\n')[0] || '(no message)'
}

export function bodyLines(message: string | null | undefined): string {
  const rest = (message ?? '').split('\n').slice(1).join('\n').trim()
  return rest
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}

export function baseName(path: string): string {
  const i = path.lastIndexOf('/')
  return i < 0 ? path : path.slice(i + 1)
}

export function extOf(path: string): string {
  const name = baseName(path)
  const i = name.lastIndexOf('.')
  return i <= 0 ? '' : name.slice(i + 1).toLowerCase()
}

/** Display name of a commit author: name, else email, else uid. */
export function authorLabel(a: {
  authorName?: string | null
  authorEmail?: string | null
  authorUid?: string | null
}): string {
  return a.authorName || a.authorEmail || a.authorUid || 'unknown'
}
