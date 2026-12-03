// The backtest page (BT-1 to BT-4; Doc 9, 9.6): stored sessions through the engine itself with AI off. You choose
// the dates, the money and each stock's strategy; the service runs them and stores nothing. The result says first
// what a backtest can't know, then shows the figures, each strategy version next to its Virtual and Paper results,
// each session, and the trades as the journal would list them.
import { useState, type FormEvent } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import type {
  BacktestChoices,
  BacktestComparison,
  BacktestRequest,
  BacktestResult,
  BacktestSide,
  StrategyChoice,
  StrategyParam,
} from '../api/types.gen'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from '../components/Problem'
import { groupDigits, newYork } from '../format'
import { useEnv, usePageTitle } from '../page'
import { cad, held, sign, signed } from '../trades'
import { factor, Figures, pct } from './Review'

/** One stock of the form: its symbol, its strategy, and what was typed for each parameter ('' keeps the default). */
export interface StockDraft {
  symbol: string
  strategy: string
  params: Record<string, string>
}

export interface Draft {
  from: string
  to: string
  startingCapitalCad: string
  usdCad: string
  halfSpread: string
  stocks: StockDraft[]
}

const DECIMAL = /^\d+(\.\d+)?$/

/** "0.5 to 3 in steps of 0.5", and "or 0 for off" where that is allowed. */
export function rangeOf(p: StrategyParam): string {
  return `${p.min} to ${p.max} in steps of ${p.step}${p.zeroMeansOff ? ', or 0 for off' : ''}`
}

/** What is wrong with the form, in the order of the page, or the request when nothing is. The service checks all of
 * it again; this only saves a round trip. */
export function requestOf(d: Draft, c: BacktestChoices): { body: BacktestRequest } | { problems: string[] } {
  const problems: string[] = []
  if (d.from === '' || d.to === '') problems.push('Choose the first and the last session.')
  else if (d.from > d.to) problems.push('The first session is after the last.')
  if (!DECIMAL.test(d.startingCapitalCad.trim())) problems.push('The starting capital must be a number, such as 100000.')
  if (!DECIMAL.test(d.usdCad.trim())) problems.push('USD.CAD must be a number, such as 1.40.')
  if (d.halfSpread.trim() !== '' && !DECIMAL.test(d.halfSpread.trim())) problems.push('The half spread must be a number, such as 0.01.')
  const stocks: BacktestRequest['stocks'] = []
  const seen = new Set<string>()
  for (const [i, s] of d.stocks.entries()) {
    const symbol = s.symbol.trim().toUpperCase()
    const name = symbol === '' ? `Stock ${i + 1}` : symbol
    if (symbol === '') problems.push(`Stock ${i + 1} has no symbol.`)
    else if (seen.has(symbol)) problems.push(`${symbol} is listed twice.`)
    seen.add(symbol)
    const strategy = c.strategies.find((x) => x.code === s.strategy)
    if (strategy === undefined) {
      problems.push(`${name} has no strategy.`)
      continue
    }
    const params: Record<string, string> = {}
    for (const p of strategy.params) {
      const typed = (s.params[p.name] ?? '').trim()
      if (typed === '') continue
      if (!DECIMAL.test(typed)) problems.push(`${name}: ${p.name} must be a number, ${rangeOf(p)}.`)
      else params[p.name] = typed
    }
    stocks.push({ symbol, strategy: strategy.code, params })
  }
  if (problems.length > 0) return { problems }
  const body: BacktestRequest = {
    from: d.from,
    to: d.to,
    startingCapitalCad: d.startingCapitalCad.trim(),
    usdCad: d.usdCad.trim(),
    stocks,
  }
  if (d.halfSpread.trim() !== '') body.halfSpread = d.halfSpread.trim()
  return { body }
}

export function Backtest() {
  const env = useEnv()
  usePageTitle(env, 'Backtest')
  const api = useApi()
  const choices = useQuery({
    queryKey: ['backtest-choices'],
    queryFn: () => api.get<BacktestChoices>('/api/v1/backtests/strategies'),
    staleTime: Infinity,
  })
  return (
    <section>
      <h1>Backtest</h1>
      <p className="quiet">
        Stored 1-minute bars through the same strategy, risk, simulator and cost code that trades, with AI off. A backtest
        places no order and stores nothing, and it is the same in every environment.
      </p>
      {choices.isPending ? <p className="quiet">Loading…</p> : choices.isError ? <ProblemNote error={choices.error} /> : <Run choices={choices.data} />}
    </section>
  )
}

function Run({ choices }: { choices: BacktestChoices }) {
  const api = useApi()
  const first = choices.strategies[0]?.code ?? ''
  const [draft, setDraft] = useState<Draft>({
    from: '',
    to: '',
    startingCapitalCad: '100000',
    usdCad: '',
    halfSpread: choices.defaultHalfSpread,
    stocks: [{ symbol: '', strategy: first, params: {} }],
  })
  const [problems, setProblems] = useState<string[]>([])
  const run = useMutation({ mutationFn: (body: BacktestRequest) => api.post<BacktestResult>('/api/v1/backtests', body) })
  const stock = (i: number, change: Partial<StockDraft>) =>
    setDraft({ ...draft, stocks: draft.stocks.map((s, n) => (n === i ? { ...s, ...change } : s)) })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (run.isPending) return
    const r = requestOf(draft, choices)
    if ('problems' in r) {
      setProblems(r.problems)
      return
    }
    setProblems([])
    run.mutate(r.body)
  }
  const text = (k: 'from' | 'to' | 'startingCapitalCad' | 'usdCad' | 'halfSpread') => ({
    value: draft[k],
    onChange: (e: { target: { value: string } }) => setDraft({ ...draft, [k]: e.target.value }),
  })

  return (
    <>
      <form className="backtest" aria-label="Backtest" onSubmit={submit} noValidate>
        <div className="filters">
          <label>
            First session
            <input type="date" name="from" {...text('from')} />
          </label>
          <label>
            Last session
            <input type="date" name="to" {...text('to')} />
          </label>
          <label>
            Starting capital, CAD
            <input name="startingCapitalCad" inputMode="decimal" {...text('startingCapitalCad')} />
          </label>
          <label>
            USD.CAD for every session
            <input name="usdCad" inputMode="decimal" placeholder="such as 1.40" {...text('usdCad')} />
          </label>
          <label>
            Half spread, USD
            <input name="halfSpread" inputMode="decimal" {...text('halfSpread')} />
          </label>
        </div>
        <p className="quiet">
          At most {choices.maxSessions} finished sessions and {choices.maxStocks} stocks a run. No rate history is stored, so one USD.CAD
          rate is used throughout.
        </p>
        {draft.stocks.map((s, i) => {
          const strategy = choices.strategies.find((x) => x.code === s.strategy)
          return (
            <fieldset key={i} className="backtest-stock" data-testid="stock">
              <legend>Stock {i + 1}</legend>
              <div className="filters">
                <label>
                  Symbol
                  <input name={`symbol-${i}`} value={s.symbol} maxLength={16} onChange={(e) => stock(i, { symbol: e.target.value })} />
                </label>
                <label>
                  Strategy
                  <select name={`strategy-${i}`} value={s.strategy} onChange={(e) => stock(i, { strategy: e.target.value, params: {} })}>
                    {choices.strategies.map((x) => (
                      <option key={x.code} value={x.code}>
                        {x.code} v{x.version}
                      </option>
                    ))}
                  </select>
                </label>
                {draft.stocks.length > 1 && (
                  <button type="button" onClick={() => setDraft({ ...draft, stocks: draft.stocks.filter((_, n) => n !== i) })}>
                    Remove {s.symbol.trim() === '' ? `stock ${i + 1}` : s.symbol.trim().toUpperCase()}
                  </button>
                )}
              </div>
              {strategy !== undefined && <Params strategy={strategy} typed={s.params} onChange={(params) => stock(i, { params })} />}
            </fieldset>
          )
        })}
        <div className="toolbar">
          <button
            type="button"
            disabled={draft.stocks.length >= choices.maxStocks}
            onClick={() => setDraft({ ...draft, stocks: [...draft.stocks, { symbol: '', strategy: first, params: {} }] })}
          >
            Add a stock
          </button>
          <button type="submit" disabled={run.isPending}>
            {run.isPending ? 'Running…' : 'Run the backtest'}
          </button>
        </div>
      </form>
      {problems.length > 0 && (
        <div className="problem" role="alert" data-testid="form-problems">
          <ul>
            {problems.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        </div>
      )}
      {run.isPending && (
        <p className="quiet" role="status">
          Running. A long range of sessions can take a minute.
        </p>
      )}
      {run.isError && (
        <p className="problem" role="alert" data-testid="refused">
          {describeError(run.error)}
        </p>
      )}
      {run.data !== undefined && !run.isPending && <Result r={run.data} />}
    </>
  )
}

function Params({ strategy, typed, onChange }: { strategy: StrategyChoice; typed: Record<string, string>; onChange: (p: Record<string, string>) => void }) {
  return (
    <details className="backtest-params">
      <summary>
        {strategy.description} Parameters: the defaults unless you type others.
      </summary>
      <div className="filters">
        {strategy.params.map((p) => (
          <label key={p.name} title={rangeOf(p)}>
            {p.name}
            <input
              name={p.name}
              inputMode="decimal"
              value={typed[p.name] ?? ''}
              placeholder={p.default}
              aria-description={rangeOf(p)}
              onChange={(e) => onChange({ ...typed, [p.name]: e.target.value })}
            />
            <span className="quiet">{rangeOf(p)}</span>
          </label>
        ))}
      </div>
    </details>
  )
}

/** The change of the whole account over the run, which includes trades still open at the last close. */
export function change(r: BacktestResult): string {
  // Cents as whole numbers, so nothing is rounded: both amounts come with two decimals.
  const cents = (a: string) => BigInt(a.replace('.', ''))
  const diff = cents(r.endingEquityCad) - cents(r.startingCapitalCad)
  const abs = (diff < 0n ? -diff : diff).toString().padStart(3, '0')
  return `${diff < 0n ? '-' : ''}${abs.slice(0, -2)}.${abs.slice(-2)}`
}

function Result({ r }: { r: BacktestResult }) {
  const moved = change(r)
  return (
    <div data-testid="result">
      <h2>
        {r.from} to {r.to}: {r.sessions} {r.sessions === 1 ? 'session' : 'sessions'}
      </h2>
      <div className="pending" data-testid="notes">
        <strong>Read this first</strong>
        <ul>
          {r.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      </div>
      <div className="totals" data-testid="totals">
        <p>
          <span className="quiet">The account:</span> <strong data-testid="start">{groupDigits(r.startingCapitalCad)} CAD</strong> to{' '}
          <strong data-testid="end">{groupDigits(r.endingEquityCad)} CAD</strong>, a change of{' '}
          <strong data-testid="change" className={`pnl-${sign(moved)}`}>
            {cad(moved)}
          </strong>
          . <span className="quiet">Closed trades:</span> <strong data-testid="total-trades">{r.stats.totals.trades}</strong>, net{' '}
          <strong data-testid="total-net" className={`pnl-${sign(r.stats.totals.netCad)}`}>
            {cad(r.stats.totals.netCad)}
          </strong>{' '}
          after <span data-testid="total-fees">{groupDigits(r.stats.totals.feesCad)} CAD</span> of fees.
          <span className="tag">simulated</span>
        </p>
      </div>
      <Figures stats={r.stats} />

      <h2>Against Virtual and Paper</h2>
      <p className="quiet">
        Each strategy version in this backtest, next to every closed trade of the same version in the Virtual and Paper journals. The
        dates differ, so this shows whether the three agree in kind, not trade for trade.
      </p>
      <div className="scroll">
        <table className="grid" data-testid="comparison">
          <thead>
            <tr>
              <th scope="col">Strategy</th>
              <th scope="col">Where</th>
              <th scope="col">Sessions closed in</th>
              <th scope="col" className="number">
                Trades
              </th>
              <th scope="col" className="number">
                Win rate
              </th>
              <th scope="col" className="number">
                Net CAD
              </th>
              <th scope="col" className="number">
                Profit factor
              </th>
              <th scope="col" className="number">
                Average trade
              </th>
              <th scope="col" className="number">
                Average hold
              </th>
            </tr>
          </thead>
          <tbody>{r.comparison.flatMap((c) => sides(c))}</tbody>
        </table>
      </div>

      <h2>What the data covered</h2>
      <table className="grid" data-testid="coverage">
        <thead>
          <tr>
            <th scope="col">Stock</th>
            <th scope="col">Strategy</th>
            <th scope="col" className="number">
              1-minute bars
            </th>
            <th scope="col" className="number">
              Daily bars before
            </th>
            <th scope="col">Sessions with no bars</th>
          </tr>
        </thead>
        <tbody>
          {r.stocks.map((s) => (
            <tr key={s.symbol} data-testid="covered">
              <th scope="row">{s.symbol}</th>
              <td className="nowrap">
                {s.strategy} v{s.strategyVersion}
              </td>
              <td className="number">{groupDigits(String(s.bars))}</td>
              <td className="number">{s.dailyBars}</td>
              <td className={s.missingSessions.length > 0 ? 'warn' : undefined}>{s.missingSessions.length === 0 ? 'None' : s.missingSessions.join(', ')}</td>
            </tr>
          ))}
        </tbody>
      </table>

      <h2>Each session</h2>
      <div className="scroll">
        <table className="grid" data-testid="days">
          <thead>
            <tr>
              <th scope="col">Session</th>
              <th scope="col" className="number">
                Trading result
              </th>
              <th scope="col" className="number">
                Equity at the close
              </th>
              <th scope="col" className="number">
                Open positions
              </th>
            </tr>
          </thead>
          <tbody>
            {r.days.map((d) => (
              <tr key={d.date} data-testid="day">
                <th scope="row">{d.date}</th>
                <td className={`number pnl-${sign(d.tradingPnlCad)}`}>{cad(d.tradingPnlCad)}</td>
                <td className="number">{groupDigits(d.equityCad)} CAD</td>
                <td className="number">{d.openPositions}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <h2>Trades</h2>
      {r.trades.length === 0 ? (
        <p data-testid="no-trades">No trade closed in these sessions.</p>
      ) : (
        <div className="scroll">
          <table className="grid journal" data-testid="trades">
            <thead>
              <tr>
                <th scope="col">Closed</th>
                <th scope="col">Stock</th>
                <th scope="col">Strategy</th>
                <th scope="col" className="number">
                  Shares
                </th>
                <th scope="col" className="number">
                  Entry to exit
                </th>
                <th scope="col" className="number">
                  Held
                </th>
                <th scope="col" className="number">
                  Net CAD
                </th>
                <th scope="col">Exit</th>
              </tr>
            </thead>
            <tbody>
              {r.trades.map((t) => (
                <tr key={t.tradeId} data-testid="trade">
                  <td>
                    <span className="nowrap">{t.sessionDate}</span> <span className="quiet nowrap">{newYork(t.closedUtc).slice(11, 16)}</span>
                  </td>
                  <th scope="row">{t.symbol}</th>
                  <td className="nowrap">{t.strategy === null ? <span className="quiet">None</span> : `${t.strategy} v${t.strategyVersion ?? '?'}`}</td>
                  <td className="number">{groupDigits(t.qty)}</td>
                  <td className="number nowrap">
                    {groupDigits(t.avgEntryPrice)} to {groupDigits(t.avgExitPrice)}
                  </td>
                  <td className="number wraps">
                    <span className="nowrap">{held(t.holdingMinutes)}</span>
                    {t.heldOvernight && <span className="tag">overnight</span>}
                  </td>
                  <td className={`number pnl-${sign(t.netCad)}`}>{t.netCad === null ? '—' : signed(t.netCad)}</td>
                  <td>{t.exitReason}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {r.alerts.length > 0 && (
        <>
          <h2>What the engine alerted on</h2>
          <ul data-testid="alerts">
            {r.alerts.map((a, i) => (
              <li key={`${i} ${a}`}>{a}</li>
            ))}
          </ul>
        </>
      )}
    </div>
  )
}

function sides(c: BacktestComparison) {
  const rows: [string, BacktestSide][] = [
    ['Backtest', c.backtest],
    ['Virtual', c.virtual],
    ['Paper', c.paper],
  ]
  return rows.map(([where, s], i) => (
    <tr key={`${c.strategy} ${c.version} ${where}`} data-testid={`compare-${c.strategy}-${where.toLowerCase()}`}>
      {i === 0 && (
        <th scope="rowgroup" rowSpan={3}>
          {c.strategy} v{c.version}
        </th>
      )}
      <td>{where}</td>
      <td className="nowrap">{s.first === null || s.last === null ? <span className="quiet">No trades yet</span> : s.first === s.last ? s.first : `${s.first} to ${s.last}`}</td>
      <td className="number">{s.stats.totals.trades}</td>
      <td className="number">{pct(s.stats.winRatePct)}</td>
      <td className={`number pnl-${sign(s.stats.totals.netCad)}`}>{cad(s.stats.totals.netCad)}</td>
      <td className="number">{factor(s.stats)}</td>
      <td className="number">{cad(s.stats.expectancyCad)}</td>
      <td className="number">{held(s.stats.avgHoldingMinutes)}</td>
    </tr>
  ))
}
