// The journal (JRN-1): every closed round trip the filters keep, with the totals the review repeats for the same
// filters (criterion 10), and the CSV export for your own analysis or your accountant (JRN-4).
import { Fragment, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, useSearchParams } from 'react-router'
import type { Env, Journal as JournalData, TradeRow, Totals } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ProblemNote } from '../components/Problem'
import { TradeFilterForm } from '../components/TradeFilters'
import { ENV_NAME } from '../env'
import { groupDigits, money, newYork } from '../format'
import { useEnv, usePageTitle } from '../page'
import { appliedFilters, cad, describeFilters, filtersFrom, held, queryOf, sign, signed, trades, withQuery } from '../trades'
import { StockLink } from '../components/StockLink'

/** Rows shown at first, and added by each "Show more". */
export const JOURNAL_PAGE = 100

export function Journal() {
  const env = useEnv()
  usePageTitle(env, 'Journal')
  const api = useApi()
  const [params] = useSearchParams()
  const filters = filtersFrom(params)
  const query = queryOf(filters)
  const journal = useQuery({
    queryKey: ['journal', env, query],
    queryFn: () => api.get<JournalData>(withQuery(`/api/v1/env/${env}/trades`, query)),
    placeholderData: (previous) => previous,
  })

  return (
    <section>
      <h1>{ENV_NAME[env]} journal</h1>
      <p className="quiet">
        Closed round trips, newest last. Dates and times are New York’s, the trading session’s; amounts in CAD are at the
        closing rate, to the cent.
      </p>
      <TradeFilterForm />
      <p className="links">
        <Link to={withQuery(`/${env}/review`, query)}>Review these trades</Link>
        <a href={withQuery(`/api/v1/env/${env}/trades.csv`, query)} download>
          Download as CSV
        </a>
      </p>
      {journal.isPending ? (
        <p className="quiet">Loading…</p>
      ) : journal.isError ? (
        <ProblemNote error={journal.error} />
      ) : (
        <div className={journal.isPlaceholderData ? 'refreshing' : undefined}>
          <TotalsLine env={env} totals={journal.data.totals} what={describeFilters(appliedFilters(journal.data.filters))} />
          {journal.data.trades.length === 0 ? (
            <p>No closed trades match these filters.</p>
          ) : (
            <TradeTable key={query} env={env} rows={journal.data.trades} />
          )}
        </div>
      )}
    </section>
  )
}

/** The totals, as the API gives them: the review shows the same numbers for the same filters. */
export function TotalsLine({ env, totals, what }: { env: Env; totals: Totals; what: string }) {
  return (
    <div className="totals" data-testid="totals">
      <p>
        <span className="quiet">{what}:</span> <strong data-testid="total-trades">{trades(totals.trades)}</strong>, net{' '}
        <strong data-testid="total-net" className={`pnl-${sign(totals.netCad)}`}>
          {cad(totals.netCad)}
        </strong>{' '}
        after <span data-testid="total-fees">{groupDigits(totals.feesCad)} CAD</span> of fees;{' '}
        <span data-testid="total-wins">{totals.wins}</span> won and <span data-testid="total-losses">{totals.losses}</span> lost.
        {env === 'virtual' && <span className="tag">simulated</span>}
      </p>
      {totals.withoutCad > 0 && (
        <p className="warn" data-testid="total-without-cad">
          {trades(totals.withoutCad)} {totals.withoutCad === 1 ? 'has' : 'have'} no CAD result yet (a USD trade with no
          closing rate), so {totals.withoutCad === 1 ? 'it is' : 'they are'} counted but not in the amounts.
        </p>
      )}
    </div>
  )
}

function TradeTable({ env, rows }: { env: Env; rows: TradeRow[] }) {
  const [shown, setShown] = useState(JOURNAL_PAGE)
  const [open, setOpen] = useState<string | null>(null)
  return (
    <>
      <div className="scroll">
        <table className="grid journal">
          <thead>
            <tr>
              <th scope="col">Closed</th>
              <th scope="col">Stock</th>
              <th scope="col">Strategy</th>
              <th scope="col">Account</th>
              <th scope="col" className="number">
                Shares
              </th>
              <th scope="col" className="number">
                Entry → exit
              </th>
              <th scope="col" className="number">
                Held
              </th>
              <th scope="col" className="number">
                Net
              </th>
              <th scope="col" className="number">
                Net CAD
              </th>
              <th scope="col">Exit</th>
            </tr>
          </thead>
          <tbody>
            {rows.slice(0, shown).map((t) => (
              <Fragment key={t.tradeId}>
                <tr data-testid="trade">
                  <td>
                    <span className="nowrap">{t.sessionDate}</span> <span className="quiet nowrap">{newYork(t.closedUtc).slice(11, 16)}</span>
                  </td>
                  <th scope="row">
                    <StockLink env={env} stock={t} />
                  </th>
                  <td className="nowrap">{t.strategy === null ? <span className="quiet">None</span> : `${t.strategy} v${t.strategyVersion ?? '?'}`}</td>
                  <td>
                    <span className="nowrap">{t.accountName}</span>
                    {t.botName !== null && <div className="quiet nowrap">{t.botName}</div>}
                  </td>
                  <td className="number">{groupDigits(t.qty)}</td>
                  <td className="number nowrap">
                    {groupDigits(t.avgEntryPrice)} → {groupDigits(t.avgExitPrice)} {t.currency}
                  </td>
                  <td className="number wraps">
                    <span className="nowrap">{held(t.holdingMinutes)}</span>
                    {t.heldOvernight && (
                      <>
                        {' '}
                        <span className="tag">overnight</span>
                      </>
                    )}
                  </td>
                  <td className="number nowrap">{money(signed(t.netPnl), t.currency)}</td>
                  <td className={`number wraps pnl-${sign(t.netCad)}`} data-testid="trade-net-cad">
                    <span className="nowrap">{t.netCad === null ? <span className="quiet">none yet</span> : signed(t.netCad)}</span>
                    {t.simulated && (
                      <>
                        {' '}
                        <span className="tag">simulated</span>
                      </>
                    )}
                  </td>
                  <td>
                    {t.exitReason}{' '}
                    <button
                      type="button"
                      className="link"
                      aria-expanded={open === t.tradeId}
                      onClick={() => setOpen(open === t.tradeId ? null : t.tradeId)}
                    >
                      {open === t.tradeId ? 'Hide' : 'Details'}
                    </button>
                  </td>
                </tr>
                {open === t.tradeId && (
                  <tr className="details">
                    <td colSpan={10}>
                      <TradeDetails env={env} t={t} />
                    </td>
                  </tr>
                )}
              </Fragment>
            ))}
          </tbody>
        </table>
      </div>
      {rows.length > shown && (
        <p>
          Showing {shown} of {rows.length}.{' '}
          <button type="button" onClick={() => setShown(shown + JOURNAL_PAGE)}>
            Show {Math.min(JOURNAL_PAGE, rows.length - shown)} more
          </button>
        </p>
      )}
    </>
  )
}

function TradeDetails({ env, t }: { env: Env; t: TradeRow }) {
  const dash = (v: string | null) => (v === null ? '—' : v)
  return (
    <dl className="facts">
      <dt>Opened</dt>
      <dd>{newYork(t.openedUtc)} New York</dd>
      <dt>Closed</dt>
      <dd>{newYork(t.closedUtc)} New York</dd>
      <dt>Why it entered</dt>
      <dd>{t.entryReason}</dd>
      <dt>Why it exited</dt>
      <dd>
        {t.exitReason}
        {t.exitNote !== null && ` (${t.exitNote})`}
      </dd>
      <dt>Market regime at entry</dt>
      <dd>{t.regime ?? 'Not recorded'}</dd>
      <dt>Gross, fees, net</dt>
      <dd>
        {money(dash(t.grossPnl), t.currency)}, {money(t.fees, t.currency)}, {money(t.netPnl, t.currency)}
      </dd>
      <dt>FX at close</dt>
      <dd>{t.fxRateAtClose === null ? (t.currency === 'CAD' ? 'None needed' : 'None recorded') : `${t.fxRateAtClose} CAD per USD`}</dd>
      <dt>Fees in CAD</dt>
      <dd>{t.feesCad === null ? '—' : `${t.feesCad} CAD`}</dd>
      <dt>Worst and best move while open</dt>
      <dd>
        {dash(t.maePct)} % and {dash(t.mfePct)} %
      </dd>
      {env === 'virtual' && (
        <>
          <dt>Fills</dt>
          <dd>Simulated in tradingd, never sent to IBKR</dd>
        </>
      )}
    </dl>
  )
}
