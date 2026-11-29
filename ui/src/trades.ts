// What the journal and the review share: the filters in the page's address, and how their figures read. The API
// works out every total (criterion 10); the pages only show them, so the two pages can't disagree.
import type { GroupBy, TradeFilters } from './api/types.gen'
import { groupDigits } from './format'

/** The filters the journal, the review and the export take (Doc 4): New York dates of the close, both included. */
export type Filters = { from: string; to: string; strategy: string; symbol: string }

export const FILTER_KEYS = ['from', 'to', 'strategy', 'symbol'] as const

export function filtersFrom(params: URLSearchParams): Filters {
  return {
    from: params.get('from')?.trim() ?? '',
    to: params.get('to')?.trim() ?? '',
    strategy: params.get('strategy')?.trim() ?? '',
    symbol: params.get('symbol')?.trim() ?? '',
  }
}

/** The filters an answer says it applied, so the totals name the trades they add up, even while newer ones load. */
export function appliedFilters(f: TradeFilters): Filters {
  return { from: f.from ?? '', to: f.to ?? '', strategy: f.strategy ?? '', symbol: f.symbol ?? '' }
}

/** "from=2026-11-02&symbol=AAPL": the filters that are set, in a fixed order, then `extra`. */
export function queryOf(f: Filters, extra: Record<string, string> = {}): string {
  const q = new URLSearchParams()
  for (const k of FILTER_KEYS) if (f[k] !== '') q.set(k, f[k])
  for (const [k, v] of Object.entries(extra)) if (v !== '') q.set(k, v)
  return q.toString()
}

/** A path with the query, or without a `?` when there is none. */
export function withQuery(path: string, query: string): string {
  return query === '' ? path : `${path}?${query}`
}

export const GROUP_BY: { key: GroupBy; label: string }[] = [
  { key: 'strategy', label: 'Strategy' },
  { key: 'stock', label: 'Stock' },
  { key: 'regime', label: 'Market regime at entry' },
  { key: 'weekday', label: 'Weekday of entry' },
  { key: 'overnight', label: 'Intraday or overnight' },
]

export function groupByFrom(params: URLSearchParams): GroupBy {
  const g = params.get('groupBy')
  return GROUP_BY.find((x) => x.key === g)?.key ?? 'strategy'
}

/** In words, what the filters keep: "Closed from 2026-11-02 to 2026-11-27, ORB, AAPL" or "Every closed trade". */
export function describeFilters(f: Filters): string {
  const parts: string[] = []
  if (f.from !== '' && f.to !== '') parts.push(f.from === f.to ? `Closed on ${f.from}` : `Closed from ${f.from} to ${f.to}`)
  else if (f.from !== '') parts.push(`Closed on or after ${f.from}`)
  else if (f.to !== '') parts.push(`Closed on or before ${f.to}`)
  if (f.strategy !== '') parts.push(`strategy ${f.strategy.toUpperCase()}`)
  if (f.symbol !== '') parts.push(`stock ${f.symbol.toUpperCase()}`)
  return parts.length === 0 ? 'Every closed trade' : parts.join(', ')
}

/** "+1,234.50", "-8.75", "0.00": an amount with its sign, grouped, never through a float. */
export function signed(amount: string): string {
  const grouped = groupDigits(amount)
  if (amount.startsWith('-')) return grouped
  return /^0+(\.0+)?$/.test(amount) ? grouped : `+${grouped}`
}

export function cad(amount: string | null): string {
  return amount === null ? '—' : `${signed(amount)} CAD`
}

/** A holding time: "45 min", "2 h 5 min", "3 d 4 h". */
export function held(minutes: number | null): string {
  if (minutes === null) return '—'
  if (minutes < 60) return `${minutes} min`
  if (minutes < 24 * 60) return minutes % 60 === 0 ? `${minutes / 60} h` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`
  const d = Math.floor(minutes / (24 * 60))
  const h = Math.floor((minutes % (24 * 60)) / 60)
  return h === 0 ? `${d} d` : `${d} d ${h} h`
}

/** "1 trade", "12 trades". */
export function trades(n: number): string {
  return n === 1 ? '1 trade' : `${groupDigits(String(n))} trades`
}

/** Which sign an amount has, for the colour of its figure: never from a float. */
export function sign(amount: string | null): 'up' | 'down' | 'flat' {
  if (amount === null || /^-?0+(\.0+)?$/.test(amount)) return 'flat'
  return amount.startsWith('-') ? 'down' : 'up'
}
