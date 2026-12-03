// The review screens (JRN-2, JRN-3): the figures for the trades the filters keep, the same figures for each group,
// each day's result and each account's equity. The totals are the journal's for the same filters (criterion 10):
// both pages show what the API worked out, and neither adds anything up itself.
import { useQuery } from '@tanstack/react-query'
import { Link, useSearchParams } from 'react-router'
import type { Env, EquityCurve, Review as ReviewData, Stats } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { DailyChart, EquityChart } from '../components/Charts'
import { ProblemNote } from '../components/Problem'
import { TradeFilterForm } from '../components/TradeFilters'
import { ENV_NAME } from '../env'
import { useEnv, usePageTitle } from '../page'
import { appliedFilters, cad, describeFilters, filtersFrom, GROUP_BY, groupByFrom, held, queryOf, sign, withQuery } from '../trades'
import { TotalsLine } from './Journal'

export function Review() {
  const env = useEnv()
  usePageTitle(env, 'Review')
  const api = useApi()
  const [params] = useSearchParams()
  const filters = filtersFrom(params)
  const groupBy = groupByFrom(params)
  const query = queryOf(filters)
  const review = useQuery({
    queryKey: ['review', env, query, groupBy],
    queryFn: () => api.get<ReviewData>(withQuery(`/api/v1/env/${env}/performance`, queryOf(filters, { groupBy }))),
    placeholderData: (previous) => previous,
  })
  const dates = queryOf({ from: filters.from, to: filters.to, strategy: '', symbol: '' })
  const equity = useQuery({
    queryKey: ['equity', env, dates],
    queryFn: () => api.get<EquityCurve>(withQuery(`/api/v1/env/${env}/equity-curve`, dates)),
    placeholderData: (previous) => previous,
  })

  return (
    <section>
      <h1>{ENV_NAME[env]} review</h1>
      <p className="quiet">
        The figures for the closed trades the filters keep. The totals are the journal’s for the same filters.
      </p>
      <TradeFilterForm withGroupBy />
      <p className="links">
        <Link to={withQuery(`/${env}/journal`, query)}>Open these trades in the journal</Link>
      </p>
      {review.isPending ? (
        <p className="quiet">Loading…</p>
      ) : review.isError ? (
        <ProblemNote error={review.error} />
      ) : (
        <ReviewFigures env={env} data={review.data} refreshing={review.isPlaceholderData} />
      )}
      <h2>Equity</h2>
      <p className="quiet">
        Each account’s whole equity at the end of each day, so the strategy and stock filters don’t apply to it.
        {env === 'virtual' && <span className="tag">simulated</span>}
      </p>
      {equity.isPending ? (
        <p className="quiet">Loading…</p>
      ) : equity.isError ? (
        <ProblemNote error={equity.error} />
      ) : (
        <div className={equity.isPlaceholderData ? 'refreshing' : undefined}>
          <EquityChart accounts={equity.data.accounts} />
        </div>
      )}
    </section>
  )
}

/** One answer of the review. Its words and links follow the filters and grouping the answer says it used, so while a
 * newer one loads, the page never pairs these figures with other filters. */
function ReviewFigures({ env, data, refreshing }: { env: Env; data: ReviewData; refreshing: boolean }) {
  const applied = appliedFilters(data.filters)
  const groupLabel = GROUP_BY.find((g) => g.key === data.groupBy)?.label ?? 'Strategy'
  const filterKey = data.groupBy === 'stock' ? 'symbol' : 'strategy'
  return (
    <div className={refreshing ? 'refreshing' : undefined}>
      <TotalsLine env={env} totals={data.total.totals} what={describeFilters(applied)} />
      <Figures stats={data.total} />
      <h2>By {groupLabel.toLowerCase()}</h2>
      {data.groups.length === 0 ? (
        <p>No closed trades match these filters.</p>
      ) : (
        <div className="scroll">
          <table className="grid" data-testid="groups">
            <thead>
              <tr>
                <th scope="col">{groupLabel}</th>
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
            <tbody>
              {data.groups.map((g) => (
                <tr key={g.key} data-testid="group">
                  <th scope="row">
                    {g.filter === null ? (
                      g.label
                    ) : (
                      <Link to={withQuery(`/${env}/journal`, queryOf({ ...applied, [filterKey]: g.filter }))}>{g.label}</Link>
                    )}
                  </th>
                  <td className="number">{g.stats.totals.trades}</td>
                  <td className="number">{pct(g.stats.winRatePct)}</td>
                  <td className={`number pnl-${sign(g.stats.totals.netCad)}`}>{cad(g.stats.totals.netCad)}</td>
                  <td className="number">{factor(g.stats)}</td>
                  <td className="number">{cad(g.stats.expectancyCad)}</td>
                  <td className="number">{held(g.stats.avgHoldingMinutes)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <h2>Each day</h2>
      <DailyChart days={data.daily} />
    </div>
  )
}

export function pct(v: string | null): string {
  return v === null ? '—' : `${v} %`
}

export function factor(s: Stats): string {
  if (s.profitFactor !== null) return s.profitFactor
  return s.totals.wins > 0 ? 'No losses' : '—'
}

export function Figures({ stats }: { stats: Stats }) {
  const tiles: [string, string, string?][] = [
    ['Win rate', pct(stats.winRatePct), 'win-rate'],
    ['Profit factor', factor(stats), 'profit-factor'],
    ['Average trade', cad(stats.expectancyCad), 'expectancy'],
    ['Average win', cad(stats.avgWinCad)],
    ['Average loss', cad(stats.avgLossCad)],
    ['Gross wins', cad(stats.grossWinCad)],
    ['Gross losses', cad(stats.grossLossCad)],
    ['Max drawdown', stats.maxDrawdownCad === '0.00' ? '0.00 CAD' : `-${stats.maxDrawdownCad} CAD`, 'drawdown'],
    ['Average hold', held(stats.avgHoldingMinutes)],
    ['Held overnight', String(stats.overnight)],
  ]
  return (
    <dl className="tiles" data-testid="figures">
      {tiles.map(([label, value, testid]) => (
        <div key={label} className="tile">
          <dt>{label}</dt>
          <dd data-testid={testid}>{value}</dd>
        </div>
      ))}
    </dl>
  )
}
