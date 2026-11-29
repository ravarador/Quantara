// The Settings page's arithmetic on limits. Values stay strings from the form to the API, so no limit passes through
// a floating-point number; the API checks every value again and is the one that decides (Doc 7, 7.7).
import type { LimitField, LimitValues } from './api/types.gen'

export type LimitKey = keyof LimitValues
export type LimitValue = LimitValues[LimitKey]

/** A plain decimal without leading or trailing zeros ("020.50" → "20.5"), or null when the text isn't one. */
export function canonical(text: string): string | null {
  const m = /^(\d+)(?:\.(\d+))?$/.exec(text.trim())
  if (m === null) return null
  const whole = m[1]!.replace(/^0+(?=\d)/, '')
  const fraction = (m[2] ?? '').replace(/0+$/, '')
  return fraction === '' ? whole : `${whole}.${fraction}`
}

/** -1, 0 or 1 for two canonical decimals, compared digit by digit. */
export function compareDecimal(a: string, b: string): number {
  const [aw = '', af = ''] = a.split('.')
  const [bw = '', bf = ''] = b.split('.')
  if (aw.length !== bw.length) return aw.length < bw.length ? -1 : 1
  if (aw !== bw) return aw < bw ? -1 : 1
  const n = Math.max(af.length, bf.length)
  const [x, y] = [af.padEnd(n, '0'), bf.padEnd(n, '0')]
  return x === y ? 0 : x < y ? -1 : 1
}

/** What the form holds for each limit: text for numbers, a boolean for flags. */
export type Draft = Record<LimitKey, string | boolean>

export function draftOf(values: LimitValues): Draft {
  const d = {} as Draft
  for (const [k, v] of Object.entries(values) as [LimitKey, LimitValue][]) d[k] = typeof v === 'boolean' ? v : String(v)
  return d
}

export function emptyDraft(fields: LimitField[]): Draft {
  const d = {} as Draft
  for (const f of fields) d[f.key as LimitKey] = f.kind === 'flag' ? false : ''
  return d
}

/** Why `input` isn't a value the database keeps for `f`, or null when it is. The same rules as the API's. */
export function problemWith(f: LimitField, input: string | boolean): string | null {
  if (f.kind === 'flag') return typeof input === 'boolean' ? null : `${f.label} must be on or off`
  const text = String(input).trim()
  if (text === '') return `${f.label} is needed`
  const c = canonical(text)
  if (c === null || (f.kind === 'count' && c.includes('.'))) {
    return f.kind === 'count' ? `${f.label} must be a whole number` : `${f.label} must be a number, such as 0.5`
  }
  const min = canonical(f.min ?? '0') ?? '0'
  const max = canonical(f.max ?? '0') ?? '0'
  const low = compareDecimal(c, min)
  if (low < 0 || (low === 0 && f.minExclusive) || compareDecimal(c, max) > 0) {
    return f.minExclusive ? `${f.label} must be more than ${min} and at most ${max}` : `${f.label} must be from ${min} to ${max}`
  }
  const places = c.split('.')[1]?.length ?? 0
  if (places > f.decimals) return `${f.label} can have at most ${f.decimals} decimal places`
  return null
}

/** The value to send: a canonical decimal string, a number, or a boolean. Only for input `problemWith` passed. */
export function toValue(f: LimitField, input: string | boolean): LimitValue {
  if (f.kind === 'flag') return input === true
  const c = canonical(String(input)) ?? String(input)
  return f.kind === 'count' ? Number(c) : c
}

/** Whether moving `f` from `was` to `is` takes more risk, less, or is no change. */
export function direction(f: LimitField, was: LimitValue, is: LimitValue): 'raise' | 'lower' | null {
  let cmp: number
  if (typeof was === 'boolean' || typeof is === 'boolean') cmp = Number(is === true) - Number(was === true)
  else if (typeof was === 'number' && typeof is === 'number') cmp = Math.sign(is - was)
  else cmp = compareDecimal(canonical(String(is)) ?? String(is), canonical(String(was)) ?? String(was))
  if (cmp === 0) return null
  const higher = cmp > 0
  return higher === (f.looser === 'higher') ? 'raise' : 'lower'
}

/** A value as the page shows it, with its unit: "0.5 % of equity", "20,000 CAD", "On". */
export function valueText(f: LimitField, v: LimitValue | undefined): string {
  if (v === undefined) return '—'
  if (typeof v === 'boolean') return v ? 'On' : 'Off'
  const text = String(v)
  const m = /^(\d+)(\.\d+)?$/.exec(text)
  const grouped = m === null ? text : `${m[1]!.replace(/\B(?=(\d{3})+(?!\d))/g, ',')}${m[2] ?? ''}`
  return f.unit === null ? grouped : `${grouped} ${f.unit}`
}

export type Edit = { key: LimitKey; field: LimitField; was: LimitValue | undefined; is: LimitValue; way: 'raise' | 'lower' | null }

/**
 * The limits the draft changes, in the page's order, with which way each moves. With nothing in effect, every limit
 * is a change.
 */
export function edits(fields: LimitField[], effective: LimitValues | null, draft: Draft): Edit[] {
  const out: Edit[] = []
  for (const field of fields) {
    const key = field.key as LimitKey
    if (problemWith(field, draft[key]) !== null) continue
    const is = toValue(field, draft[key])
    const was = effective?.[key]
    if (was === undefined) {
      out.push({ key, field, was, is, way: null })
      continue
    }
    const way = direction(field, was, is)
    if (way !== null) out.push({ key, field, was, is, way })
  }
  return out
}
