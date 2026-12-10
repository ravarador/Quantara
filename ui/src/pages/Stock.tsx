// One stock's page (UNI-6): its stored bars as a chart with the 20- and 50-bar moving averages and the volume, the
// latest stored bar's close and change, and where its quote will be once there is market data (Phase 3). Every
// figure is the API's; the page only draws them.
import { useState, type FormEvent } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useParams, useSearchParams } from 'react-router'
import type { Bars, LivePrice, Quote, StockSearch } from '../api/types.gen'
import { isProblem } from '../api/client'
import { useApi } from '../api/hooks'
import { barTime, PriceChart, signedChange } from '../components/Charts'
import { ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { groupDigits, newYork } from '../format'
import { newer, useLivePrice } from '../live'
import { useEnv, usePageTitle } from '../page'
import { intervalFrom, listing, RANGES, rangeOf, stockPath } from '../stocks'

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
  // Prices as they come: each quote is the newest price, and each complete minute bar means the stored bars have
  // grown, so the chart asks again a moment later, once the service has written it.
  const qc = useQueryClient()
  const live = useLivePrice(
    symbol,
    () => {
      setTimeout(() => void qc.invalidateQueries({ queryKey: ['bars', symbol] }), BAR_SETTLE_MS)
    },
    // A price that came while the socket was not yet following (or was down) is only on the quote route.
    () => void qc.invalidateQueries({ queryKey: ['quote', symbol] }),
  )
  const price = newer(quote.data?.price ?? null, live.price)
  // How the chart is drawn is the reader's choice, kept while the page is open.
  const [draw, setDraw] = useState<'line' | 'candles'>('line')
  const [averages, setAverages] = useState(false)
  const [volume, setVolume] = useState(true)
  const today = newYork(new Date().toISOString()).slice(0, 10)
  const range = rangeOf(interval, from, to, today)
  const choose = (next: Record<string, string>) => {
    const p = new URLSearchParams(params)
    for (const [k, v] of Object.entries(next)) {
      if (v === '') p.delete(k)
      else p.set(k, v)
    }
    setParams(p)
  }

  const ranges = (
    <nav className="ranges" aria-label="Range">
      {RANGES.map((r) => {
        const q = new URLSearchParams(which)
        if (r.interval !== '1d') q.set('interval', r.interval)
        const since = r.since?.(today)
        if (since !== undefined) q.set('from', since)
        return (
          <Link key={r.key} to={`?${q.toString()}`} aria-current={r.key === range ? 'page' : undefined} title={r.title}>
            {r.label}
          </Link>
        )
      })}
    </nav>
  )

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
          {bars.isPending ? (
            <>
              {ranges}
              <p className="quiet">Loading…</p>
            </>
          ) : bars.isError ? (
            <>
              {ranges}
              <ProblemNote error={bars.error} />
            </>
          ) : (
            <div className={bars.isPlaceholderData ? 'refreshing' : undefined}>
              <Latest data={bars.data} price={price} />
              <div className="chart-controls">
                {ranges}
                <div className="segmented" role="group" aria-label="Chart type">
                  <button type="button" aria-pressed={draw === 'line'} onClick={() => setDraw('line')}>
                    Line
                  </button>
                  <button type="button" aria-pressed={draw === 'candles'} onClick={() => setDraw('candles')}>
                    Candles
                  </button>
                </div>
                <label>
                  <input type="checkbox" checked={averages} onChange={(e) => setAverages(e.target.checked)} /> Averages
                </label>
                <label>
                  <input type="checkbox" checked={volume} onChange={(e) => setVolume(e.target.checked)} /> Volume
                </label>
              </div>
              <PriceChart bars={bars.data.bars} interval={bars.data.interval} currency={bars.data.stock.currency} draw={draw} averages={averages} volume={volume} />
              {bars.data.more && (
                <p className="quiet">
                  These are the newest {bars.data.bars.length} bars of the dates. Choose shorter dates to see the ones before them.
                </p>
              )}
            </div>
          )}
          <details className="custom-dates" open={range === null}>
            <summary>Custom dates</summary>
            <DateRange key={`${from}|${to}`} from={from} to={to} onChange={(f, t) => choose({ from: f, to: t })} />
          </details>
          {price === null && <QuoteNote quote={quote.data} error={quote.error} />}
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
      <strong>No live price yet.</strong> {quote.reason}
    </p>
  )
}

/** What the newest bar's label means to the reader. */
const LABELS: Record<string, { text: string; cls: string }> = {
  LIVE: { text: 'Live', cls: 'badge-live' },
  DELAYED: { text: 'Delayed', cls: 'badge-delayed' },
  SIMULATED: { text: 'Simulated', cls: 'badge-stored' },
  HISTORICAL: { text: 'Stored', cls: 'badge-stored' },
}

/** How long after a bar's event the chart asks for the bars again: the service writes them in batches. */
export const BAR_SETTLE_MS = 2_000

/** The price as it comes from the market data session: the last trade, or the bid where the feed sends no trades. */
function Streaming({ price, currency }: { price: LivePrice; currency: string }) {
  const label = LABELS[price.label] ?? { text: price.label.toLowerCase(), cls: 'badge-stored' }
  return (
    <div className="hero" data-testid="streaming">
      <p className="price">
        <span data-testid="live-price">
          {groupDigits(price.last ?? price.bid)} <span className="unit">{currency}</span>
        </span>{' '}
        <span className="quiet since">
          bid {groupDigits(price.bid)} · ask {groupDigits(price.ask)}
        </span>
      </p>
      <p className="as-of">
        <span className={`badge ${label.cls}`} data-testid="price-label">
          {label.text}
        </span>{' '}
        <span className="quiet">
          {price.last === null ? 'Bid' : 'Last trade'} at {newYork(price.atUtc).slice(11)} New York
        </span>
      </p>
    </div>
  )
}

function Latest({ data, price }: { data: Bars; price: LivePrice | null }) {
  const last = data.bars[data.bars.length - 1]
  if (last === undefined) return price === null ? null : <Streaming price={price} currency={data.stock.currency} />
  const cls = last.change === null || last.change === '0' ? '' : last.change.startsWith('-') ? 'pnl-down' : 'pnl-up'
  const label = LABELS[last.label] ?? { text: last.label.toLowerCase(), cls: 'badge-stored' }
  const daily = data.interval === '1d'
  return (
    <div className="latest" data-testid="latest">
      {price !== null && <Streaming price={price} currency={data.stock.currency} />}
      <div className={price === null ? 'hero' : 'hero hero-stored'}>
        <p className="price">
          <span data-testid="last-close">
            {groupDigits(last.close)} <span className="unit">{data.stock.currency}</span>
          </span>{' '}
          <span className={`move ${cls}`.trim()} data-testid="last-change">
            {signedChange(last)}
          </span>{' '}
          <span className="quiet since">{daily ? 'from the day before' : 'from the bar before'}</span>
        </p>
        <p className="as-of">
          <span className={`badge ${label.cls}`} data-testid={price === null ? 'price-label' : 'bar-label'}>
            {label.text}
          </span>{' '}
          <span className="quiet">
            {daily ? 'Close of' : 'Bar starting'} {barTime(last.startUtc, data.interval)}
            {!daily && ' New York'}
          </span>
        </p>
      </div>
      <dl className="tiles">
        <div className="tile">
          <dt>Open</dt>
          <dd>{groupDigits(last.open)}</dd>
        </div>
        <div className="tile">
          <dt>High</dt>
          <dd>{groupDigits(last.high)}</dd>
        </div>
        <div className="tile">
          <dt>Low</dt>
          <dd>{groupDigits(last.low)}</dd>
        </div>
        <div className="tile">
          <dt>Volume</dt>
          <dd>{groupDigits(last.volume)}</dd>
        </div>
      </dl>
    </div>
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
