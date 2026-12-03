// The stand-in tradingd's calibration report (B64), with the shapes of the generated types: the scripted Paper week
// of the Rust tests, and whatever report a test sets instead.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { CalibrationView, Env } from '../api/types.gen'
import { asked, BASE, needsSession, problem } from './fixtures'

const spread = (count: number, median: string, min: string, max: string) => ({ count, median, min, max })

/** Seven Paper orders and twenty acknowledgements, with the figures the Rust tests work out by hand. */
export const WEEK: CalibrationView = {
  env: 'paper',
  from: '2026-11-28',
  to: '2026-12-04',
  today: '2026-12-04',
  simModelVersion: 'sim-1',
  versions: [
    {
      version: 'sim-1',
      current: true,
      orders: 7,
      both: 4,
      simOnly: 1,
      brokerOnly: 1,
      neither: 1,
      lateMs: spread(4, '175', '-100', '400'),
      worsePerShare: spread(4, '0.01', '-0.01', '0.05'),
      worseUsd: '6.50',
      predictedShares: '1530',
      actualShares: '460',
      byBasis: [
        { basis: 'Marketable', predicted: 2, both: 2, lateMs: spread(2, '25', '-100', '150'), worsePerShare: spread(2, '0.005', '-0.01', '0.02') },
        { basis: 'Queue', predicted: 1, both: 0, lateMs: null, worsePerShare: null },
        { basis: 'Stop', predicted: 2, both: 2, lateMs: spread(2, '300', '200', '400'), worsePerShare: spread(2, '0.025', '0', '0.05') },
      ],
    },
  ],
  arrival: { setting: 'arrival_ms', nowMs: 300, measured: spread(20, '110.5', '101', '120'), suggestedMs: 111, needed: 20 },
  stop: { setting: 'stop_ms', nowMs: 250, measured: spread(2, '300', '200', '400'), suggestedMs: null, needed: 20 },
}

export const EMPTY: CalibrationView = {
  ...WEEK,
  versions: [],
  arrival: { ...WEEK.arrival, measured: null, suggestedMs: null },
  stop: { ...WEEK.stop, measured: null },
}

const state: { report: (env: Env, to: string | null) => CalibrationView } = { report: () => WEEK }

/** The report the next requests get, by environment and the week's last day (null when none was asked for). */
export function calibrationReport(of: (env: Env, to: string | null) => CalibrationView) {
  state.report = of
}

export function resetCalibration() {
  state.report = () => WEEK
}

export const calibrationHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/env/:env/calibration`, ({ params, request }) => {
    const refused = needsSession()
    if (refused) return refused
    const env = params.env as Env
    const to = new URL(request.url).searchParams.get('to')
    asked.push(`calibration ${env} ${to ?? ''}`.trim())
    if (env === 'virtual') return problem(400, 'VALIDATION', 'Bad request', 'Virtual has no calibration report')
    const r = state.report(env, to)
    return HttpResponse.json({ ...r, env, ...(to === null ? {} : { to }) })
  }),
]
