// What the bot is doing now, on each environment's overview: the trades still open, which the journal only shows
// once they close, and the strategy Claude last gave each stock with its reason. The page asks again every 15
// seconds, so a fill shows without a reload.
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router'
import type { Activity as ActivityData, Env, OpenTrade, StockAssignment } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ProblemNote } from './Problem'
import { ENV_NAME } from '../env'
import { groupDigits, newYork } from '../format'
import { StockLink } from './StockLink'

export const ACTIVITY_POLL_MS = 15_000
export const NO_TRADE = 'NO_TRADE'

/** "BREAKOUT_SWING" → "Breakout swing". A code nobody has seen is still readable. */
export function strategyName(code: string): string {
  const words = code.replaceAll('_', ' ').toLowerCase()
  return words.charAt(0).toUpperCase() + words.slice(1)
}

/** "0.600" → "60%". */
export function confidence(c: string | null): string {
  if (c === null) return '—'
  const n = Number(c)
  return Number.isFinite(n) ? `${Math.round(n * 100)}%` : c
}

/** New York's date and minute: "2026-12-08 10:23". */
function minute(utc: string): string {
  return newYork(utc).slice(0, 16)
}

/** A price as it came, without the zeros the database pads it with: "17.010000" → "17.01". */
export function price(p: string): string {
  const m = /^(-?\d+)\.(\d\d\d*?)0*$/.exec(p)
  return groupDigits(m === null ? p : `${m[1]}.${m[2]}`)
}

/** A number of shares without the database's padding: "5.0000" → "5", "2.5000" → "2.5". */
export function shares(q: string): string {
  return groupDigits(/^-?\d+\.\d+$/.test(q) ? q.replace(/\.?0+$/, '') : q)
}

export function Activity({ env }: { env: Env }) {
  const api = useApi()
  const activity = useQuery({
    queryKey: ['activity', env],
    queryFn: () => api.get<ActivityData>(`/api/v1/env/${env}/activity`),
    refetchInterval: ACTIVITY_POLL_MS,
  })
  if (activity.isPending) return <p className="quiet">Loading…</p>
  if (activity.isError) return <ProblemNote error={activity.error} />
  const assigned = activity.data.assignments.filter((a) => a.strategy !== NO_TRADE)
  const left = activity.data.assignments.filter((a) => a.strategy === NO_TRADE)
  return (
    <>
      <h2>Open trades</h2>
      {activity.data.openTrades.length === 0 ? (
        <p data-testid="no-open-trades">
          {ENV_NAME[env]} holds nothing right now. Closed trades are in the <Link to={`/${env}/journal`}>journal</Link>.
        </p>
      ) : (
        <OpenTrades env={env} rows={activity.data.openTrades} />
      )}
      <h2>Claude’s assignments</h2>
      <p className="quiet">
        The strategy each stock was last given, and why. A stock only trades while it has a strategy, and then only when
        that strategy’s own entry conditions are met. Times are New York’s.
      </p>
      {activity.data.assignments.length === 0 ? (
        <p data-testid="no-assignments">Claude hasn’t assigned any stock in the last 7 days.</p>
      ) : (
        <>
          {assigned.length === 0 ? (
            <p data-testid="none-assigned">No stock has a strategy right now: Claude left every one alone.</p>
          ) : (
            <Assignments env={env} rows={assigned} />
          )}
          {left.length > 0 && (
            <details data-testid="left-alone">
              <summary>
                {left.length} {left.length === 1 ? 'stock' : 'stocks'} left alone (no trade)
              </summary>
              <Assignments env={env} rows={left} />
            </details>
          )}
        </>
      )}
    </>
  )
}

function OpenTrades({ env, rows }: { env: Env; rows: OpenTrade[] }) {
  return (
    <div className="scroll">
      <table className="grid">
        <thead>
          <tr>
            <th scope="col">Stock</th>
            <th scope="col">Opened</th>
            <th scope="col">Strategy</th>
            <th scope="col" className="number">
              Shares
            </th>
            <th scope="col" className="number">
              Entry
            </th>
            <th scope="col" className="number">
              Stop
            </th>
            <th scope="col" className="number">
              Target
            </th>
            <th scope="col">Account</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((t) => (
            <tr key={t.tradeId} data-testid="open-trade">
              <th scope="row">
                <StockLink env={env} stock={t} />
                {env === 'virtual' && <span className="tag">simulated</span>}
              </th>
              <td className="nowrap">{minute(t.openedUtc)}</td>
              <td>{strategyName(t.entryReason)}</td>
              <td className="number">{shares(t.qty)}</td>
              <td className="number nowrap">
                {price(t.avgEntryPrice)} {t.currency}
              </td>
              <td className="number">{t.stop === null ? '—' : price(t.stop)}</td>
              <td className="number">{t.target === null ? '—' : price(t.target)}</td>
              <td>
                <span className="nowrap">{t.accountName}</span>
                {t.botName !== null && <div className="quiet nowrap">{t.botName}</div>}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function Assignments({ env, rows }: { env: Env; rows: StockAssignment[] }) {
  return (
    <div className="scroll">
      <table className="grid">
        <thead>
          <tr>
            <th scope="col">Stock</th>
            <th scope="col">Strategy</th>
            <th scope="col" className="number">
              Confidence
            </th>
            <th scope="col">Since</th>
            <th scope="col">Claude’s reason</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((a) => (
            <tr key={a.symbol} data-testid="assignment">
              <th scope="row">
                <StockLink env={env} stock={a} />
              </th>
              <td className="nowrap">{a.strategy === NO_TRADE ? <span className="quiet">No trade</span> : strategyName(a.strategy)}</td>
              <td className="number">{confidence(a.confidence)}</td>
              <td className="nowrap">{minute(a.atUtc)}</td>
              <td className="wraps">{a.explanation ?? <span className="quiet">Not kept for this one</span>}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
