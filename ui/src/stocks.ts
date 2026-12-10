// What the stock screens share: where a stock's own page is, and how a listing and an approval read.
import type { Env, Interval, Stock, UniverseEntry } from './api/types.gen'

/** A stock's page in an environment. The exchange and currency name the listing, as a symbol can have two. */
export function stockPath(env: Env, s: Pick<Stock, 'symbol' | 'exchange' | 'currency'>, interval?: Interval): string {
  const q = new URLSearchParams({ exchange: s.exchange, currency: s.currency })
  if (interval !== undefined && interval !== '1d') q.set('interval', interval)
  return `/${env}/stocks/${encodeURIComponent(s.symbol)}?${q.toString()}`
}

/** "NASDAQ · USD". */
export function listing(s: Pick<Stock, 'exchange' | 'currency'>): string {
  return `${s.exchange} · ${s.currency}`
}

/** How long an approval lasts: "Standing" or "2026-11-27 only". */
export function lasts(e: Pick<UniverseEntry, 'scope' | 'tradingDate'>): string {
  return e.scope === 'standing' ? 'Standing' : `${e.tradingDate ?? ''} only`
}

export const INTERVALS: { key: Interval; label: string }[] = [
  { key: '1d', label: 'Days' },
  { key: '1m', label: 'Minutes' },
  { key: '5s', label: '5 seconds' },
]

/** `days` days before a `YYYY-MM-DD` date, as another. */
export function daysBefore(day: string, days: number): string {
  const d = new Date(`${day}T00:00:00Z`)
  d.setUTCDate(d.getUTCDate() - days)
  return d.toISOString().slice(0, 10)
}

/**
 * The stretches the stock page offers with one tap. Each is a bar size the API stores and, for the shorter daily
 * ones, the day to start from; the API caps how many bars a chart shows (an hour of 5-second bars, a session of
 * minutes, about a year of days).
 */
export const RANGES: { key: string; label: string; title: string; interval: Interval; since?: (today: string) => string }[] = [
  { key: '1h', label: '1H', title: 'The last hour of 5-second bars', interval: '5s' },
  { key: '1d', label: '1D', title: 'The last session, minute by minute', interval: '1m' },
  { key: '1m', label: '1M', title: 'A month of days', interval: '1d', since: (t) => daysBefore(t, 30) },
  { key: '3m', label: '3M', title: 'Three months of days', interval: '1d', since: (t) => daysBefore(t, 91) },
  { key: '1y', label: '1Y', title: 'About a year of days', interval: '1d' },
]

/** Which of the stretches the address asks for, or null for dates of the reader's own. */
export function rangeOf(interval: Interval, from: string, to: string, today: string): string | null {
  if (to !== '') return null
  const found = RANGES.find((r) => r.interval === interval && (r.since?.(today) ?? '') === from)
  return found?.key ?? null
}

/** The chart sizes the API takes; anything else is a day chart. */
export function intervalFrom(text: string | null): Interval {
  return INTERVALS.find((i) => i.key === text)?.key ?? '1d'
}

/** The exchanges IBKR names most often, offered when a stock is added by hand. */
export const EXCHANGES = ['NASDAQ', 'NYSE', 'ARCA', 'AMEX', 'BATS', 'TSX']
