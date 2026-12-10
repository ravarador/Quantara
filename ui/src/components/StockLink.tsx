// A stock's symbol as a link to its chart page, wherever a table names a stock. A full listing (exchange and
// currency) goes straight to it; a bare symbol lets the stock page find it, or ask which listing where two share it.
import { Link } from 'react-router'
import type { Env } from '../api/types.gen'

type Named = { symbol: string; exchange?: string; currency?: string }

/** The stock page's address for a symbol, with whatever of its listing is known. */
export function chartPath(env: Env, s: Named): string {
  const q = new URLSearchParams()
  if (s.exchange !== undefined && s.exchange !== '') q.set('exchange', s.exchange)
  if (s.currency !== undefined && s.currency !== '') q.set('currency', s.currency)
  const text = q.toString()
  return `/${env}/stocks/${encodeURIComponent(s.symbol)}${text === '' ? '' : `?${text}`}`
}

export function StockLink({ env, stock }: { env: Env; stock: Named }) {
  return (
    <Link to={chartPath(env, stock)} className="stock-link" title={`${stock.symbol}'s chart`}>
      {stock.symbol}
    </Link>
  )
}
