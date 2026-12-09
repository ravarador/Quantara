// The first page of each environment: the holds on its bot that only you can clear, what the bot is doing now (its
// open trades and Claude's assignments), then its accounts.
import { useQuery } from '@tanstack/react-query'
import type { Account, Env } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { Activity } from '../components/Activity'
import { Holds } from '../components/Holds'
import { ProblemNote } from '../components/Problem'
import { ENV_MEANING, ENV_NAME } from '../env'
import { money } from '../format'
import { useEnv, usePageTitle } from '../page'

/** Where the account's money is, in words that can't be mistaken for another environment's. */
function broker(env: Env, a: Account): string {
  if (env === 'virtual') return 'None: simulated in tradingd'
  return a.brokerAccountCode ?? 'Not set yet'
}

export function Overview() {
  const env = useEnv()
  usePageTitle(env, 'Overview')
  const api = useApi()
  const accounts = useQuery({
    queryKey: ['accounts', env],
    queryFn: () => api.get<Account[]>(`/api/v1/env/${env}/accounts`),
  })

  return (
    <section>
      <h1>{ENV_NAME[env]} overview</h1>
      <p className="quiet">{ENV_MEANING[env]}.</p>
      {/* The key starts the panel afresh in each environment, so a PIN typed for one is never sent for another. */}
      <Holds key={env} env={env} />
      <Activity env={env} />
      <h2>Accounts</h2>
      {accounts.isPending ? (
        <p className="quiet">Loading…</p>
      ) : accounts.isError ? (
        <ProblemNote error={accounts.error} />
      ) : accounts.data.length === 0 ? (
        <p>There are no {ENV_NAME[env]} accounts yet.</p>
      ) : (
        <table className="grid">
          <thead>
            <tr>
              <th scope="col">Account</th>
              <th scope="col" className="number">
                Starting capital
              </th>
              <th scope="col">IBKR account</th>
              <th scope="col">Status</th>
            </tr>
          </thead>
          <tbody>
            {/* Only this environment's accounts, even if the API ever sent another's. */}
            {accounts.data
              .filter((a) => a.env === env)
              .map((a) => (
                <tr key={a.accountId}>
                  <th scope="row">{a.name}</th>
                  <td className="number">
                    {a.startingCapital === null ? '—' : money(a.startingCapital, a.baseCurrency)}
                    {env === 'virtual' && a.startingCapital !== null && <span className="tag">simulated</span>}
                  </td>
                  <td>{broker(env, a)}</td>
                  <td>{a.status}</td>
                </tr>
              ))}
          </tbody>
        </table>
      )}
    </section>
  )
}
