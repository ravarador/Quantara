// The health page (Doc 10, 10.5): this environment's two gates with every reason a gate is blocked, and each check
// of the health board that this environment depends on.
import { useQuery } from '@tanstack/react-query'
import type { CheckRow, CheckState, GateView, StatusReport } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { duration, when } from '../format'
import { useEnv, usePageTitle } from '../page'

/** How often the page asks again. The board's shortest limit is 30 s, so 5 s shows a change well before it matters. */
export const STATUS_POLL_MS = 5_000

export const STATE_TEXT: Record<CheckState, string> = {
  healthy: 'Healthy',
  degraded: 'Degraded',
  down: 'Down',
  missing: 'No report yet',
  stale: 'Too old',
  fromTheFuture: 'Dated in the future',
}

function Gate({ title, gate, testId }: { title: string; gate: GateView; testId: string }) {
  return (
    <div className={`gate ${gate.open ? 'gate-open' : 'gate-blocked'}`} data-testid={testId}>
      <h3>
        {title}: <span className="gate-state">{gate.open ? 'open' : 'blocked'}</span>
      </h3>
      {gate.reasons.length > 0 && (
        <ul>
          {gate.reasons.map((r) => (
            <li key={r}>{r}</li>
          ))}
        </ul>
      )}
    </div>
  )
}

function CheckLine({ c }: { c: CheckRow }) {
  return (
    <tr data-testid={`check-${c.key}`} className={`check-${c.state}`}>
      <th scope="row">{c.name}</th>
      <td>
        <span className={`state state-${c.state}`}>{STATE_TEXT[c.state]}</span>
      </td>
      <td className="number">{c.ageMs === null ? '—' : `${duration(c.ageMs)} ago`}</td>
      <td className="number">{duration(c.ttlMs)}</td>
      <td>{c.detail ?? ''}</td>
    </tr>
  )
}

export function Health() {
  const env = useEnv()
  usePageTitle(env, 'Health')
  const api = useApi()
  const status = useQuery({
    queryKey: ['status'],
    queryFn: () => api.get<StatusReport>('/api/v1/status'),
    refetchInterval: STATUS_POLL_MS,
  })

  if (status.isPending) return <p className="quiet">Loading…</p>
  if (status.isError && status.data === undefined) return <ProblemNote error={status.error} />
  const s = status.data
  const gates = s.environments.find((g) => g.env === env)
  // The shared checks, then this environment's own; the others are on their own health pages.
  const checks = s.checks.filter((c) => c.env === null || c.env === env)

  return (
    <section>
      <h1>{ENV_NAME[env]} health</h1>
      {status.isError && <ProblemNote error={status.error} />}
      <p className="quiet">
        {s.version}, running since {when(s.startedUtc)}. This page asks again every {duration(STATUS_POLL_MS)}.
      </p>
      <h2>Gates</h2>
      {gates === undefined ? (
        <p className="problem" role="alert">
          The service sent no gates for {ENV_NAME[env]}.
        </p>
      ) : (
        <div className="gates">
          <Gate title="New entries" gate={gates.entries} testId="gate-entries" />
          <Gate title="Exits, stops and cancels" gate={gates.sending} testId="gate-sending" />
        </div>
      )}
      <h2>Checks</h2>
      <table className="grid">
        <thead>
          <tr>
            <th scope="col">Check</th>
            <th scope="col">State</th>
            <th scope="col" className="number">
              Last report
            </th>
            <th scope="col" className="number">
              Limit
            </th>
            <th scope="col">Detail</th>
          </tr>
        </thead>
        <tbody>
          {checks.map((c) => (
            <CheckLine key={c.key} c={c} />
          ))}
        </tbody>
      </table>
    </section>
  )
}
