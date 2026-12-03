// The calibration page (Doc 9, 9.10; B64): for a Paper or Live week, what the shadow simulator predicted next to what
// IBKR did, and what the measurements say about arrival_ms and stop_ms. The page only reads: a setting changes when
// you change it. Virtual has no report, because there the simulator's fill is the fill.
import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { CalibrationTuning, CalibrationVersion, CalibrationView, Env, SpreadView } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { groupDigits } from '../format'
import { useEnv, usePageTitle } from '../page'

/** "-100" → "100 ms earlier", "175" → "175 ms later": IBKR's first fill against the predicted one. */
export function lateWords(ms: string): string {
  return ms.startsWith('-') ? `${groupDigits(ms.slice(1))} ms earlier` : `${groupDigits(ms)} ms later`
}

/** "-0.01" → "0.01 USD better", "0.05" → "0.05 USD worse": IBKR's price against the predicted one. */
export function worseWords(usd: string): string {
  return usd.startsWith('-') ? `${groupDigits(usd.slice(1))} USD better` : `${groupDigits(usd)} USD worse`
}

function Spread({ s, words }: { s: SpreadView | null; words: (v: string) => string }) {
  if (s === null) return <>No order to compare</>
  return (
    <>
      {words(s.median)}
      {s.count > 1 && (
        <span className="quiet">
          {' '}
          (from {words(s.min)} to {words(s.max)})
        </span>
      )}
    </>
  )
}

const SETTING_MEANING: Record<string, string> = {
  arrival_ms: 'From sending an order to IBKR’s acknowledgement',
  stop_ms: 'From a stop’s trigger to its fill',
}

function measuredWords(t: CalibrationTuning): string {
  const m = t.measured
  if (m === null) return 'Nothing measured this week'
  const range = m.count > 1 ? ` (from ${groupDigits(m.min)} to ${groupDigits(m.max)})` : ''
  if (t.setting === 'stop_ms') {
    const stops = m.count === 1 ? '1 stop' : `${m.count} stops`
    const spread = m.count > 1 ? ` (from ${lateWords(m.min)} to ${lateWords(m.max)})` : ''
    return `${stops} filled ${lateWords(m.median)} than predicted${spread}`
  }
  return `${groupDigits(m.median)} ms${range} over ${m.count === 1 ? '1 order' : `${m.count} orders`}`
}

function suggestedWords(t: CalibrationTuning): string {
  if (t.suggestedMs !== null) return t.suggestedMs === t.nowMs ? `${t.suggestedMs} ms, as it is now` : `${t.suggestedMs} ms`
  const has = t.measured?.count ?? 0
  return `Needs ${t.needed} measurements, has ${has}`
}

function Tuning({ t }: { t: CalibrationTuning }) {
  return (
    <tr data-testid={`tuning-${t.setting}`}>
      <th scope="row">
        <code>{t.setting}</code>
        <div className="quiet">{SETTING_MEANING[t.setting] ?? ''}</div>
      </th>
      <td>{t.nowMs} ms</td>
      <td>{measuredWords(t)}</td>
      <td>{suggestedWords(t)}</td>
    </tr>
  )
}

const BASIS_MEANING: Record<string, string> = {
  Marketable: 'Took the displayed bid or ask',
  PriceCame: 'The other side came to the resting price',
  TradeThrough: 'A trade printed through the resting price',
  Queue: 'Enough traded at the price to clear the queue',
  Stop: 'A triggered stop',
}

function Version({ v }: { v: CalibrationVersion }) {
  const counts: [string, number][] = [
    ['Orders', v.orders],
    ['Both filled', v.both],
    ['Only the simulator filled', v.simOnly],
    ['Only IBKR filled', v.brokerOnly],
    ['Neither filled', v.neither],
  ]
  return (
    <section data-testid={`version-${v.version}`}>
      <h2>
        Simulator version {v.version}
        {v.current ? ' (in force now)' : ' (an earlier version)'}
      </h2>
      <table className="grid">
        <tbody>
          {counts.map(([name, n]) => (
            <tr key={name}>
              <th scope="row">{name}</th>
              <td>{n}</td>
            </tr>
          ))}
          <tr>
            <th scope="row">IBKR’s first fill, against the prediction</th>
            <td>
              <Spread s={v.lateMs} words={lateWords} />
            </td>
          </tr>
          <tr>
            <th scope="row">IBKR’s price a share, against the prediction</th>
            <td>
              <Spread s={v.worsePerShare} words={worseWords} />
            </td>
          </tr>
          <tr>
            <th scope="row">That, over the shares IBKR filled</th>
            <td>{v.both === 0 ? 'No order to compare' : worseWords(v.worseUsd)}</td>
          </tr>
          <tr>
            <th scope="row">Shares filled</th>
            <td>
              {groupDigits(v.predictedShares)} predicted, {groupDigits(v.actualShares)} at IBKR
            </td>
          </tr>
        </tbody>
      </table>
      {v.byBasis.length > 0 && (
        <table className="grid" aria-label="By the rule that made the predicted fill">
          <caption className="quiet">By the rule that made the predicted fill</caption>
          <thead>
            <tr>
              <th scope="col">Rule</th>
              <th scope="col" className="number">
                Predicted
              </th>
              <th scope="col" className="number">
                IBKR filled too
              </th>
              <th scope="col">First fill</th>
              <th scope="col">Price a share</th>
            </tr>
          </thead>
          <tbody>
            {v.byBasis.map((b) => (
              <tr key={b.basis} data-testid={`basis-${v.version}-${b.basis}`}>
                <th scope="row" title={BASIS_MEANING[b.basis]}>
                  {b.basis}
                </th>
                <td className="number">{b.predicted}</td>
                <td className="number">{b.both}</td>
                <td>
                  <Spread s={b.lateMs} words={lateWords} />
                </td>
                <td>
                  <Spread s={b.worsePerShare} words={worseWords} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  )
}

function Report({ env, r }: { env: Env; r: CalibrationView }) {
  return (
    <>
      <p data-testid="week">
        {r.from} to {r.to}, New York days. Simulator version in force: {r.simModelVersion}.
      </p>
      <h2>What the week says about the settings</h2>
      <table className="grid">
        <thead>
          <tr>
            <th scope="col">Setting</th>
            <th scope="col">Now</th>
            <th scope="col">Measured</th>
            <th scope="col">Suggested</th>
          </tr>
        </thead>
        <tbody>
          <Tuning t={r.arrival} />
          <Tuning t={r.stop} />
        </tbody>
      </table>
      <p className="quiet">
        Nothing here changes a setting. {env === 'paper' && 'Paper can’t tune impact_ticks or queue_fraction: IBKR fills paper orders from the top of the book, so those wait for Live.'}
      </p>
      {r.versions.length === 0 ? (
        <p>No {ENV_NAME[env]} order was shadowed in this week.</p>
      ) : (
        r.versions.map((v) => <Version key={v.version} v={v} />)
      )}
    </>
  )
}

export function Calibration() {
  const env = useEnv()
  usePageTitle(env, 'Calibration')
  const api = useApi()
  const [day, setDay] = useState('')
  const report = useQuery({
    queryKey: ['calibration', env, day],
    queryFn: () => api.get<CalibrationView>(`/api/v1/env/${env}/calibration${day === '' ? '' : `?to=${day}`}`),
    placeholderData: (previous) => previous,
    enabled: env !== 'virtual',
  })
  if (env === 'virtual')
    return (
      <section>
        <h1>Virtual calibration</h1>
        <p>
          Virtual has no calibration report: here the simulator’s fill is the fill, so there is nothing to compare it with. The report is on the Paper
          and Live pages, where each order also goes to a shadow simulator.
        </p>
      </section>
    )
  return (
    <section>
      <h1>{ENV_NAME[env]} calibration</h1>
      <p className="quiet">
        Every {ENV_NAME[env]} order also goes to a shadow simulator fed the same quotes and prints. This sets what it predicted next to what IBKR did, a
        week at a time.
      </p>
      <div className="toolbar">
        <form onSubmit={(e) => e.preventDefault()} aria-label="Week">
          <label>
            Week ending (New York)
            <input type="date" value={day === '' ? (report.data?.today ?? '') : day} onChange={(e) => setDay(e.target.value)} />
          </label>
        </form>
      </div>
      {report.isPending ? <p className="quiet">Loading…</p> : report.isError ? <ProblemNote error={report.error} /> : <Report env={env} r={report.data} />}
    </section>
  )
}
