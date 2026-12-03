// Every page's frame: the environment badge, the Live banner, the menu, the Halt button and the banner while a halt
// stops this environment, Live's arming on every Live page, and the sign-in page while nobody is signed in.
import { Link, NavLink, Outlet, useLocation, useParams } from 'react-router'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { Env } from '../api/types.gen'
import { ApiError } from '../api/client'
import { ME, useApi, useMe } from '../api/hooks'
import { useAlerts, worst } from '../alerts'
import { ENV_NAME, ENVS, parseEnv } from '../env'
import { useEnv, usePageTitle } from '../page'
import { ArmingBanner } from './Arming'
import { EnvBadge, LiveBanner } from './EnvMarks'
import { HaltBanner, HaltControl } from './Halt'
import { ProblemNote } from './Problem'
import { SignIn } from '../pages/SignIn'

export function Shell() {
  const { env: text } = useParams()
  const env = parseEnv(text)
  if (env === null) return <UnknownEnvironment text={text ?? ''} />
  return <EnvShell env={env} />
}

function EnvShell({ env }: { env: Env }) {
  const me = useMe()
  const api = useApi()
  const qc = useQueryClient()
  const { pathname } = useLocation()
  // The rest of the path after /{env}/, so switching environment keeps the page.
  const rest = pathname.split('/').slice(2).join('/')
  const signOut = useMutation({
    mutationFn: () => api.post<null>('/api/v1/auth/logout'),
    onSettled: () => {
      qc.removeQueries({ predicate: (q) => q.queryKey[0] !== ME[0] })
      qc.setQueryData(ME, null)
    },
  })
  const user = me.data ?? null
  const alerts = useAlerts(user !== null)
  const needYou = alerts.data?.active ?? []

  return (
    <div className={`shell shell-${env}`} data-env={env}>
      {env === 'live' && <LiveBanner />}
      <header className="topbar">
        <EnvBadge env={env} />
        {user !== null && (
          <nav className="menu" aria-label="Pages">
            <NavLink to={`/${env}`} end>
              Overview
            </NavLink>
            <NavLink to={`/${env}/alerts`}>
              Alerts
              {needYou.length > 0 && <AlertCount count={needYou.length} severity={worst(needYou)} />}
            </NavLink>
            <NavLink to={`/${env}/stocks`}>Stocks</NavLink>
            <NavLink to={`/${env}/scanner`}>Scanner</NavLink>
            <NavLink to={`/${env}/journal`}>Journal</NavLink>
            <NavLink to={`/${env}/review`}>Review</NavLink>
            <NavLink to={`/${env}/promote`}>Promote</NavLink>
            <NavLink to={`/${env}/backtest`}>Backtest</NavLink>
            <NavLink to={`/${env}/calibration`}>Calibration</NavLink>
            <NavLink to={`/${env}/reconciliation`}>Reconciliation</NavLink>
            <NavLink to={`/${env}/health`}>Health</NavLink>
            <NavLink to={`/${env}/audit`}>Audit</NavLink>
            <NavLink to={`/${env}/settings`}>Settings</NavLink>
          </nav>
        )}
        <nav className="switcher" aria-label="Environment">
          {ENVS.map((e) => (
            <Link key={e} to={`/${e}/${rest}`} className={`switch switch-${e}`} aria-current={e === env ? 'true' : undefined}>
              {ENV_NAME[e]}
            </Link>
          ))}
        </nav>
        {user !== null && <HaltControl env={env} />}
        {user !== null && (
          <div className="who">
            <span>{user.username}</span>
            <button type="button" onClick={() => signOut.mutate()} disabled={signOut.isPending}>
              Sign out
            </button>
          </div>
        )}
      </header>
      {user !== null && <HaltBanner env={env} />}
      {user !== null && env === 'live' && <ArmingBanner />}
      <main className="page">
        {me.isPending ? (
          <p className="quiet">Loading…</p>
        ) : me.data === null ? (
          <SignIn env={env} />
        ) : me.isError && !(me.error instanceof ApiError) && me.data === undefined ? (
          // The service isn't answering at all, so no page could load: say only that, and keep asking.
          <ProblemNote error={me.error} />
        ) : (
          <>
            {/* The service answers but can't say who is signed in, as when its database is away. The pages that
                don't need the database, such as Health, still work. */}
            {me.isError && <ProblemNote error={me.error} />}
            <Outlet />
          </>
        )}
      </main>
    </div>
  )
}

/** How many alerts need you, in the colour of the worst of them. */
function AlertCount({ count, severity }: { count: number; severity: string | null }) {
  return (
    <span className={`count count-${severity ?? 'info'}`} data-testid="alert-count">
      <span aria-hidden="true">{count}</span>
      <span className="visually-hidden">, {count === 1 ? '1 needs you' : `${count} need you`}</span>
    </span>
  )
}

function UnknownEnvironment({ text }: { text: string }) {
  usePageTitle(null, 'Not found')
  return (
    <main className="page lost">
      <h1>There's no environment called “{text}”</h1>
      <p>Every page belongs to one of the three. Pick one:</p>
      <ul>
        {ENVS.map((e) => (
          <li key={e}>
            <Link to={`/${e}`}>{ENV_NAME[e]}</Link>
          </li>
        ))}
      </ul>
    </main>
  )
}

/** A path inside an environment that isn't a page. */
export function NoSuchPage() {
  const env = useEnv()
  usePageTitle(env, 'Not found')
  return (
    <section>
      <h1>No such page</h1>
      <p>
        <Link to={`/${env}`}>Back to the {ENV_NAME[env]} overview</Link>
      </p>
    </section>
  )
}
