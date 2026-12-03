// Small cron helpers for the Automations UI. Only "simple" expressions
// (fixed minute and hour, any day of month/month, optional weekday list) are
// described and previewed client-side; everything else relies on the server's
// nextRunAt.

export interface CronPreset {
  label: string
  cron: string
}

export const cronPresets: CronPreset[] = [
  { label: 'Every hour', cron: '0 * * * *' },
  { label: 'Every day at 08:00', cron: '0 8 * * *' },
  { label: 'Weekdays at 09:00', cron: '0 9 * * 1-5' },
  { label: 'Every Monday at 09:00', cron: '0 9 * * 1' },
  { label: 'Every Friday at 17:00', cron: '0 17 * * 5' },
  { label: '1st of the month at 09:00', cron: '0 9 1 * *' },
]

const dayNames = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']
const pad = (n: number) => String(n).padStart(2, '0')

interface Simple {
  minute: number
  hour: number
  days: number[] | null // weekdays 0-6, null = every day
}

function parseDays(field: string): number[] | null | undefined {
  if (field === '*') return null
  const out = new Set<number>()
  for (const part of field.split(',')) {
    const m = /^(\d)(?:-(\d))?$/.exec(part)
    if (!m) return undefined
    const a = Number(m[1])
    const b = m[2] === undefined ? a : Number(m[2])
    if (a > 7 || b > 7 || a > b) return undefined
    for (let i = a; i <= b; i++) out.add(i % 7)
  }
  return [...out].sort()
}

function parseSimple(cron: string): Simple | null {
  const f = cron.trim().split(/\s+/)
  if (f.length !== 5 || f[2] !== '*' || f[3] !== '*') return null
  if (!/^\d{1,2}$/.test(f[0]) || !/^\d{1,2}$/.test(f[1])) return null
  const minute = Number(f[0])
  const hour = Number(f[1])
  if (minute > 59 || hour > 23) return null
  const days = parseDays(f[4])
  if (days === undefined) return null
  return { minute, hour, days }
}

export function describeCron(cron: string | null | undefined): string {
  if (!cron) return 'No schedule'
  const preset = cronPresets.find((p) => p.cron === cron.trim())
  if (preset) return preset.label
  const s = parseSimple(cron)
  if (!s) return `Cron ${cron}`
  const time = `${pad(s.hour)}:${pad(s.minute)}`
  if (s.days === null) return `Every day at ${time}`
  if (s.days.length === 5 && [1, 2, 3, 4, 5].every((d) => s.days!.includes(d))) return `Weekdays at ${time}`
  return `${s.days.map((d) => dayNames[d]).join(', ')} at ${time}`
}

export function isValidTimezone(tz: string): boolean {
  try {
    new Intl.DateTimeFormat('en', { timeZone: tz })
    return true
  } catch {
    return false
  }
}

export function timezones(): string[] {
  const supported = (Intl as unknown as { supportedValuesOf?: (k: string) => string[] }).supportedValuesOf
  const list = supported ? supported('timeZone') : []
  return list.includes('UTC') ? list : ['UTC', ...list]
}

function partsIn(tz: string, date: Date) {
  const parts = new Intl.DateTimeFormat('en-US', {
    timeZone: tz, hourCycle: 'h23', year: 'numeric', month: 'numeric', day: 'numeric',
    hour: 'numeric', minute: 'numeric', second: 'numeric',
  }).formatToParts(date)
  const get = (t: string) => Number(parts.find((p) => p.type === t)?.value)
  return { y: get('year'), mo: get('month'), d: get('day'), h: get('hour'), mi: get('minute'), s: get('second') }
}

/** UTC instant for a wall-clock time in a zone (two-pass offset correction). */
function zonedToUtc(tz: string, y: number, mo: number, d: number, h: number, mi: number): Date {
  const wall = Date.UTC(y, mo - 1, d, h, mi)
  let guess = wall
  for (let i = 0; i < 2; i++) {
    const p = partsIn(tz, new Date(guess))
    const asWall = Date.UTC(p.y, p.mo - 1, p.d, p.h, p.mi, p.s)
    guess -= asWall - wall
  }
  return new Date(guess)
}

/** Next run times for simple cron expressions, or null when not previewable. */
export function nextRuns(cron: string, tz: string, count = 3, from = new Date()): Date[] | null {
  const s = parseSimple(cron)
  if (!s || !isValidTimezone(tz)) return null
  const today = partsIn(tz, from)
  const out: Date[] = []
  for (let offset = 0; offset < 400 && out.length < count; offset++) {
    const day = new Date(Date.UTC(today.y, today.mo - 1, today.d + offset))
    if (s.days && !s.days.includes(day.getUTCDay())) continue
    const at = zonedToUtc(tz, day.getUTCFullYear(), day.getUTCMonth() + 1, day.getUTCDate(), s.hour, s.minute)
    if (at.getTime() > from.getTime()) out.push(at)
  }
  return out
}
