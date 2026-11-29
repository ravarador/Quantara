// One stock's page (UNI-6): its stored bars as a chart with the 20- and 50-bar moving averages and the volume, the
// latest stored bar's close and change, and where its quote will be once there is market data (Phase 3). Every
// figure is the API's; the page only draws them.
import { useState, type FormEvent } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, useParams, useSearchParams } from 'react-router'
import type { Bars, Quote, StockSearch } from '../api/types.gen'
import { isProblem } from '../api/client'
import { useApi } from '../api/hooks'
import { barTime, PriceChart, signedChange } from '../components/Charts'
import { ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { groupDigits } from '../format'
import { useEnv, usePageTitle } from '../page'
import { INTERVALS, intervalFrom, listing, stockPath } from '../stocks'

export function StockPage() {
  const env = useEnv()
  const api = useApi()
  const symbol = (useParams().symbol ?? '').toUpperCase()
  usePageTitle(env, symbol)
  const [params, setParams] = useSearchParams()
  const interval = intervalFrom(params.get('interval'))
  const exchange = params.get('exchange') ?? ''
  const currency = params.get('currency') ?? ''
  const from = params.get('from') ?? ''
  const to = params.get('to') ?? ''
  const which = new URLSearchParams()
  if (exchange !== '') which.set('exchange', exchange)
  if (currency !== '') which.set('currency', currency)
  const ask = new URLSearchParams(which)
  ask.set('interval', interval)
  if (from !== '') ask.set('from', from)
  if (to !== '') ask.set('to', to)
  const bars = useQuery({
    queryKey: ['bars', symbol, ask.toString()],
    queryFn: () => api.get<Bars>(`/api/v1/market/${encodeURIComponent(symbol)}/bars?${ask.toString()}`),
    placeholderData: (previous) => previous,
  })
  const quote = useQuery({
    queryKey: ['quote', symbol, which.toString()],
    queryFn: () => api.get<Quote>(`/api/v1/market/${encodeURIComponent(symbol)}/quote?${which.toString()}`),
  })
  const stock = bars.data?.stock ?? quote.data?.stock
  const choose = (next: Record<string, string>) => {
    const p = new URLSearchParams(params)
    for (const [k, v] of Object.entries(next)) {
      if (v === '') p.delete(k)
      else p.set(k, v)
    }
    setParams(p)
  }

  return (
    <section className="stock">
      <p className="links">
        <Link to={`/${env}/stocks`}>All {ENV_NAME[env]} stocks</Link>
      </p>
      <h1>
        {symbol} {stock?.name != null && <span className="quiet">{stock.name}</span>}
      </h1>
      {stock !== undefined && <p className="quiet">{listing(stock)}</p>}
      {bars.isError && isProblem(bars.error, 'VALIDATION') && bars.error.problem.fields?.includes('exchange') ? (
        <Listings symbol={symbol} env={env} detail={bars.error.problem.detail} />
      ) : (
        <>
          <QuoteNote quote={quote.data} error={quote.error} />
          <nav className="intervals" aria-label="Bar size">
            {INTERVALS.map((i) => (
              <Link
                key={i.key}
                to={stock === undefined ? `?${new URLSearchParams({ ...Object.fromEntries(which), interval: i.key }).toString()}` : stockPath(env, stock, i.key)}
                aria-current={i.key === interval ? 'page' : undefined}
              >
                {i.label}
              </Link>
            ))}
          </nav>
          <DateRange key={`${from}|${to}`} from={from} to={to} onChange={(f, t) => choose({ from: f, to: t })} />
          {bars.isPending ? (
            <p className="quiet">Loading…</p>
          ) : bars.isError ? (
            <ProblemNote error={bars.error} />
          ) : (
            <div className={bars.isPlaceholderData ? 'refreshing' : undefined}>
              <Latest data={bars.data} />
              <PriceChart bars={bars.data.bars} interval={bars.data.interval} currency={bars.data.stock.currency} />
              {bars.data.more && (
                <p className="quiet">
                  These are the newest {bars.data.bars.length} bars of the dates. Choose shorter dates to see the ones before them.
                </p>
              )}
            </div>
          )}
        </>
      )}
    </section>
  )
}

function QuoteNote({ quote, error }: { quote: Quote | undefined; error: unknown }) {
  if (error !== null && error !== undefined) return <ProblemNote error={error} />
  if (quote === undefined || quote.available) return null
  return (
    <p className="note" data-testid="quote">
      <strong>Quotes are not available yet.</strong> {quote.reason}
    </p>
  )
}

function Latest({ data }: { data: Bars }) {
  const last = data.bars[data.bars.length - 1]
  if (last === undefined) return null
  const cls = last.change === null || last.change === '0' ? '' : last.change.startsWith('-') ? 'pnl-down' : 'pnl-up'
  return (
    <dl className="tiles" data-testid="latest">
      <div className="tile">
        <dt>Last stored close</dt>
        <dd data-testid="last-close">
          {groupDigits(last.close)} {data.stock.currency}
        </dd>
      </div>
      <div className="tile">
        <dt>Change from the bar before</dt>
        <dd className={cls} data-testid="last-change">
          {signedChange(last)}
        </dd>
      </div>
      <div className="tile">
        <dt>Volume</dt>
        <dd>{groupDigits(last.volume)}</dd>
      </div>
      <div className="tile">
        <dt>{data.interval === '1d' ? 'Day' : 'Bar (New York)'}</dt>
        <dd>
          {barTime(last.startUtc, data.interval)} <span className="tag">{last.label.toLowerCase()}</span>
        </dd>
      </div>
    </dl>
  )
}

function DateRange({ from, to, onChange }: { from: string; to: string; onChange: (from: string, to: string) => void }) {
  const [f, setF] = useState(from)
  const [t, setT] = useState(to)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    onChange(f, t)
  }
  return (
    <form className="inline" onSubmit={submit} aria-label="Dates">
      <label>
        From
        <input type="date" value={f} onChange={(e) => setF(e.target.value)} />
      </label>
      <label>
        To
        <input type="date" value={t} onChange={(e) => setT(e.target.value)} />
      </label>
      <button type="submit">Show</button>
      {(from !== '' || to !== '') && (
        <button type="button" onClick={() => onChange('', '')}>
          Latest bars
        </button>
      )}
    </form>
  )
}

/** A symbol with more than one listing: the page asks which one, from the search. */
function Listings({ symbol, env, detail }: { symbol: string; env: ReturnType<typeof useEnv>; detail: string | null }) {
  const api = useApi()
  const found = useQuery({
    queryKey: ['stocks', symbol],
    queryFn: () => api.get<StockSearch>(`/api/v1/instruments?q=${encodeURIComponent(symbol)}`),
  })
  const same = (found.data?.stocks ?? []).filter((s) => s.symbol === symbol)
  return (
    <>
      <p>{detail ?? `${symbol} has more than one listing.`} Which one?</p>
      <ul>
        {same.map((s) => (
          <li key={s.instrumentId}>
            <Link to={stockPath(env, s)}>
              {s.symbol} on {s.exchange} in {s.currency}
            </Link>
          </li>
        ))}
      </ul>
    </>
  )
}
