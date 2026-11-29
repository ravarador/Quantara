// The alerts (Doc 10, 10.9; NOT-1): what needs you now, from all three environments, and the last 100. A condition,
// such as the database being down, clears by itself once it stops holding; an event, such as 5 wrong PINs, stays
// until you acknowledge it.
import { useState } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { AlertsView, AlertView } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from '../components/Problem'
import { ALERTS, ALERTS_POLL_MS, SEVERITY_TEXT, standing, useAlerts } from '../alerts'
import { ENV_NAME } from '../env'
import { duration, when } from '../format'
import { useEnv, usePageTitle } from '../page'

export function Alerts() {
  const env = useEnv()
  usePageTitle(env, 'Alerts')
  const q = useAlerts()

  return (
    <section className="alerts">
      <h1>Alerts</h1>
      <p className="quiet">
        Every alert from all three environments shows here as soon as it is raised. This page asks again every{' '}
        {duration(ALERTS_POLL_MS)}.
      </p>
      {q.isPending ? (
        <p className="quiet">Loading…</p>
      ) : q.isError && q.data === undefined ? (
        <ProblemNote error={q.error} />
      ) : (
        <>
          {q.isError && <ProblemNote error={q.error} />}
          <h2>Needs you</h2>
          {q.data.active.length === 0 ? (
            <p className="verdict verdict-good" data-testid="nothing-needs-you">
              Nothing needs you right now.
            </p>
          ) : (
            <ul className="alert-list" aria-label="Alerts that need you">
              {q.data.active.map((a) => (
                <ActiveAlert key={a.alertId} alert={a} />
              ))}
            </ul>
          )}
          <h2>History</h2>
          <p className="quiet">
            {q.data.recent.length === 1 ? 'The last alert.' : `The last ${q.data.recent.length} alerts, newest first.`} A
            condition raised before the service last started shows again if it still holds.
          </p>
          {q.data.recent.length === 0 ? (
            <p className="quiet">No alerts yet.</p>
          ) : (
            <div className="scroll">
              <table className="grid alert-history">
                <thead>
                  <tr>
                    <th scope="col">Raised</th>
                    <th scope="col">Severity</th>
                    <th scope="col">Environment</th>
                    <th scope="col">What happened</th>
                    <th scope="col">Now</th>
                  </tr>
                </thead>
                <tbody>
                  {q.data.recent.map((a) => (
                    <tr key={a.alertId} data-testid={`history-${a.alertId}`}>
                      <td className="nowrap" data-label="Raised">
                        {when(a.raisedUtc)}
                      </td>
                      <td data-label="Severity">
                        <Severity alert={a} />
                      </td>
                      <td data-label="Environment">{a.env === null ? 'All' : ENV_NAME[a.env]}</td>
                      <td>{a.message}</td>
                      <td data-label="Now">{standing(a)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
    </section>
  )
}

function Severity({ alert }: { alert: AlertView }) {
  return <span className={`severity severity-${alert.severity}`}>{SEVERITY_TEXT[alert.severity]}</span>
}

function ActiveAlert({ alert: a }: { alert: AlertView }) {
  const api = useApi()
  const qc = useQueryClient()
  const [error, setError] = useState<string | null>(null)
  const ack = useMutation({
    mutationFn: () => api.post<AlertView>(`/api/v1/alerts/${a.alertId}/ack`),
    onSuccess: (done) => {
      setError(null)
      // Off the list at once; the next ask confirms it.
      qc.setQueryData<AlertsView>(ALERTS, (v) =>
        v === undefined
          ? v
          : {
              active: v.active.filter((x) => x.alertId !== done.alertId),
              recent: v.recent.map((x) => (x.alertId === done.alertId ? done : x)),
            },
      )
      void qc.invalidateQueries({ queryKey: ALERTS })
    },
    onError: (e) => {
      setError(describeError(e))
      void qc.invalidateQueries({ queryKey: ALERTS })
    },
  })

  return (
    <li className={`alert alert-${a.severity}`} data-testid={`alert-${a.alertId}`}>
      <div className="alert-head">
        <Severity alert={a} />
        {a.env !== null && <span className={`env-tag env-tag-${a.env}`}>{ENV_NAME[a.env]}</span>}
        <span className="quiet">since {when(a.raisedUtc)}</span>
      </div>
      <p className="alert-message">{a.message}</p>
      {a.kind === 'event' ? (
        <button type="button" onClick={() => ack.mutate()} disabled={ack.isPending}>
          {ack.isPending ? 'Acknowledging…' : 'Acknowledge'}
        </button>
      ) : (
        <p className="quiet alert-note">It clears by itself once it stops holding.</p>
      )}
      {error !== null && (
        <p className="problem" role="alert">
          {error}
        </p>
      )}
    </li>
  )
}
