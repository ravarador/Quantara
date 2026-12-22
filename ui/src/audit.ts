// The audit page's plain words (Doc 10, 10.4): an action or actor code such as SIGN_IN as "Sign in", and a row's JSON
// details as a list of "what: value" pairs. The stored row stays as it is; the page keeps the raw text one click away.

/** "SIGN_IN" → "Sign in", "BOT_PROMOTED" → "Bot promoted". Anything that isn't a code is shown as it is. */
export function codeWords(code: string): string {
  if (!/^[A-Z0-9]+(?:_[A-Z0-9]+)*$/.test(code)) return code
  const words = code.toLowerCase().split('_').map((w) => KEEP_CAPS[w] ?? w)
  const first = words[0]!
  words[0] = first === first.toLowerCase() ? first.charAt(0).toUpperCase() + first.slice(1) : first
  return words.join(' ')
}

/** Short forms that read better kept in capitals. */
const KEEP_CAPS: Record<string, string> = {
  ai: 'AI',
  cad: 'CAD',
  fx: 'FX',
  ibkr: 'IBKR',
  id: 'ID',
  pin: 'PIN',
  pnl: 'P&L',
  usd: 'USD',
  utc: 'UTC',
  url: 'URL',
}

/** "fromValue", "from_value" or "FROM_VALUE" → "From value". */
export function keyWords(key: string): string {
  // A date, as in each day's balance before and after a correction, stays one.
  if (/^\d{4}-\d\d-\d\d$/.test(key)) return key
  const spaced = key
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/[_\-.]+/g, ' ')
    .trim()
    .toLowerCase()
  if (spaced === '') return key
  const words = spaced.split(/\s+/).map((w) => KEEP_CAPS[w] ?? w)
  const first = words[0]!
  words[0] = first === first.toLowerCase() ? first.charAt(0).toUpperCase() + first.slice(1) : first
  return words.join(' ')
}

/** A trading rule's code, such as "S03_COSTS_TOO_HIGH", as "Costs too high (S03)", as the docs number it. */
function ruleWords(v: string): string {
  const rule = /^([ERS]\d\d)_([A-Z0-9_]+)$/.exec(v)
  return rule === null ? v : `${codeWords(rule[2]!)} (${rule[1]})`
}

/** One value in words: text as it is, true/false as Yes/No, null as "none", a list joined, anything nested as compact JSON. */
function valueWords(v: unknown): string {
  if (v === null || v === undefined) return 'none'
  if (typeof v === 'boolean') return v ? 'Yes' : 'No'
  if (typeof v === 'string') return v === '' ? '(empty)' : ruleWords(v)
  if (typeof v === 'number') return String(v)
  if (Array.isArray(v)) {
    if (v.length === 0) return 'none'
    if (v.every((x) => x === null || ['string', 'number', 'boolean'].includes(typeof x))) return v.map(valueWords).join(', ')
  }
  if (typeof v === 'object' && !Array.isArray(v)) {
    const entries = Object.entries(v as Record<string, unknown>)
    const flat = (x: unknown) => x === null || typeof x !== 'object'
    // A change: {"from":5,"to":4} reads "from 5 to 4".
    if (entries.length === 2 && 'from' in v && 'to' in v && entries.every(([, x]) => flat(x)))
      return `from ${valueWords((v as { from: unknown }).from)} to ${valueWords((v as { to: unknown }).to)}`
    if (entries.every(([, x]) => flat(x))) return entries.map(([k, x]) => `${keyWords(k)} ${valueWords(x)}`).join(', ')
    // One level deeper, as a limits change keeps each limit's from and to.
    if (entries.every(([, x]) => flat(x) || (!Array.isArray(x) && Object.values(x as object).every(flat))))
      return entries.map(([k, x]) => `${keyWords(k)} ${valueWords(x)}`).join('; ')
  }
  return JSON.stringify(v)
}

export type DetailPair = { key: string; value: string }

/**
 * A row's details as pairs, or null when they aren't a JSON object (plain text, or a value that won't parse), which the
 * page then shows as it is.
 */
export function detailPairs(details: string | null): DetailPair[] | null {
  if (details === null || details.trim() === '') return null
  let parsed: unknown
  try {
    parsed = JSON.parse(details)
  } catch {
    return null
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) return null
  return Object.entries(parsed as Record<string, unknown>).map(([k, v]) => ({ key: keyWords(k), value: valueWords(v) }))
}
