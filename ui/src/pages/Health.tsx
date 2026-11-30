// The health page (Doc 10, 10.5): this environment's two gates with every reason a gate is blocked, each check of
// the health board that this environment depends on, and the service's three watches: the heartbeat to
// healthchecks.io (Doc 10, 10.9), the backups on this PC as msdb records them (Doc 10, 10.8), and their copy off the
// PC (Doc 11, 11.10).
import type { ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router'
import type { BackupCopyView, BackupMonitorView, CheckRow, CheckState, Env, GateView, HeartbeatView, StatusReport } from '../api/types.gen'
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

/** One watch's row: the state it shows in, in words, and what it means. */
type Watch = { state: CheckState; label: string; detail: ReactNode }

export function heartbeatWatch(h: HeartbeatView, env: Env): Watch {
  if (!h.configured) {
    return {
      state: 'missing',
      label: 'Not set up',
      detail: (
        <>
          Nothing emails you if the service stops. Store the healthchecks.io ping URL in{' '}
          <Link to={`/${env}/settings`}>Settings</Link> under Secrets.
        </>
      ),
    }
  }
  const last = h.lastPingUtc === null ? '' : ` Last ping ${when(h.lastPingUtc)}.`
  const refused = h.answered ? '' : ` healthchecks.io didn't take it: ${h.problem ?? 'no reason given'}.`
  if (h.failing) {
    return {
      state: 'down',
      label: 'Pinging /fail',
      detail: (
        <>
          healthchecks.io emails you: entries have been suspended for 5 minutes in market hours.{last}
          {refused}
          <ul>
            {h.why.map((w) => (
              <li key={w}>{w}</li>
            ))}
          </ul>
        </>
      ),
    }
  }
  if (!h.answered) return { state: 'degraded', label: 'Not taken', detail: `${refused.trim()}${last}` }
  return { state: 'healthy', label: 'Pinging', detail: `Every minute, so a stopped service emails you.${last}` }
}

/** A number of minutes as the health board counts them: "4 min ago", "7 h ago". */
function minutesAgo(m: number): string {
  return `${duration(m * 60_000)} ago`
}

export function backupsWatch(m: BackupMonitorView | null): Watch {
  if (m === null) {
    return {
      state: 'missing',
      label: 'Not set up',
      detail: 'Nothing watches the backups: tradingd.toml has no [backup] section (Doc 11, 11.8 and 11.10).',
    }
  }
  if (m.checkedUtc === null) {
    return { state: 'missing', label: 'Not read yet', detail: "msdb's backup history is read every 15 minutes." }
  }
  if (m.problems.length > 0) {
    return {
      state: 'down',
      label: 'Needs you',
      detail: (
        <ul>
          {m.problems.map((p) => (
            <li key={p}>{p}</li>
          ))}
        </ul>
      ),
    }
  }
  const full = m.fullMinutesAgo === null ? '' : `Last full backup ${minutesAgo(m.fullMinutesAgo)}`
  const log = m.logMinutesAgo === null ? '' : `, last log backup ${minutesAgo(m.logMinutesAgo)}`
  const key = m.certificateExpiry === null ? '' : ` The backup key expires on ${m.certificateExpiry}.`
  return { state: 'healthy', label: 'Running', detail: `${full}${log}.${key}` }
}

export function backupWatch(b: BackupCopyView | null): Watch {
  if (b === null) {
    return {
      state: 'missing',
      label: 'Not set up',
      detail:
        'Nothing copies the backups off this PC, so losing the PC loses them too. The copy goes to a USB drive or OneDrive (Doc 11, 11.9).',
    }
  }
  if (b.problem !== null) {
    return {
      state: 'down',
      label: 'Needs you',
      detail: (
        <>
          {b.problem}
          {b.finishedUtc !== null && <> Last copy {when(b.finishedUtc)}.</>}
        </>
      ),
    }
  }
  if (b.checkedUtc === null) return { state: 'missing', label: 'Not read yet', detail: 'The status file is read every minute.' }
  if (b.finishedUtc === null) {
    return { state: 'missing', label: 'No status yet', detail: "The copy's status file can't be read yet." }
  }
  if (b.ok === false) {
    return {
      state: 'degraded',
      label: 'Failed last time',
      detail: `The copy at ${when(b.finishedUtc)} failed: ${b.errors.join('; ') || 'it gave no reason'}. The alert comes if it keeps failing for 10 minutes.`,
    }
  }
  return {
    state: 'healthy',
    label: 'Working',
    detail: `Last copy ${when(b.finishedUtc)}, ${b.copied ?? 0} ${b.copied === 1 ? 'file' : 'files'} copied.`,
  }
}

function WatchLine({ name, w, testId }: { name: string; w: Watch; testId: string }) {
  return (
    <tr data-testid={testId} className={`check-${w.state}`}>
      <th scope="row">{name}</th>
      <td>
        <span className={`state state-${w.state}`}>{w.label}</span>
      </td>
      <td>{w.detail}</td>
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
      <h2>Watches</h2>
      <table className="grid watches">
        <thead>
          <tr>
            <th scope="col">Watch</th>
            <th scope="col">State</th>
            <th scope="col">Detail</th>
          </tr>
        </thead>
        <tbody>
          <WatchLine name="Heartbeat" w={heartbeatWatch(s.heartbeat, env)} testId="watch-heartbeat" />
          <WatchLine name="Backups on this PC" w={backupsWatch(s.backupMonitor)} testId="watch-backups" />
          <WatchLine name="Backup copy off the PC" w={backupWatch(s.backupCopy)} testId="watch-backup" />
        </tbody>
      </table>
    </section>
  )
}
