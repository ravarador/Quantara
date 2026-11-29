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

/** The chart sizes the API takes; anything else is a day chart. */
export function intervalFrom(text: string | null): Interval {
  return INTERVALS.find((i) => i.key === text)?.key ?? '1d'
}

/** The exchanges IBKR names most often, offered when a stock is added by hand. */
export const EXCHANGES = ['NASDAQ', 'NYSE', 'ARCA', 'AMEX', 'BATS', 'TSX']
