// The promotion page (ENV-6; Doc 12, 12.9): the verdict first, every item of the gate with its figures and every
// reason a promotion is blocked at once, then your PIN. A bot goes one step at a time, Virtual to Paper to Live, and
// the service checks again where it writes the record, so what this page shows is never what decides.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { Env, GateItem, PromotionCheck, PromotionDone, PromotionRequest } from '../api/types.gen'
import { ApiError } from '../api/client'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { when } from '../format'
import { useEnv, usePageTitle } from '../page'
import { pinRefusal } from '../pin'

/** Where a bot of each environment goes next; Live is the last. */
export const NEXT: Record<Env, Env | null> = { virtual: 'paper', paper: 'live', live: null }

/** What each item of the gate asks (Doc 12, 12.9). */
export const ITEM_ASKS: Record<string, string> = {
  C1: 'The audit chain was checked in the last 60 minutes and has no bad rows',
  C2: 'No reconciliation difference is open',
  C3: 'No Critical alert is open',
  C4: 'Cash and positions match the ledger and the executions',
  C5: 'Log backup at most 35 minutes old, full backup at most 26 hours old, restore drill passed within 8 days',
  C6: "SQL Server's edition isn't Developer",
  V1: 'At least 10 sessions running and 20 round trips in Virtual',
  L1: "Each of the 21 Paper tests passed in its latest run, and the latest runs span at least 14 days",
  L2: 'At least 50 Paper entries, every one with a confirmed stop at the broker within 10 seconds',
  L3: 'At least 20 kills mid-submission, each leaving no duplicate and a reconciled state',
  L4: 'Flatten-all sent every exit within 5 seconds',
  L5: 'All 16 checks on the PC passed',
  L6: 'At least 20 sessions running and 40 round trips in Paper',
  L7: 'Net trading result after costs above zero',
  L8: 'Profit factor after costs at least 1.2',
  L9: 'Net result still above zero with every fill one cent worse',
  L10: 'No daily-loss or drawdown halt in the last 10 sessions',
  L11: 'Your answers: market data terms, the day-trading rule, the live account code and base currency',
  F1: 'Round trips, wins, overnight holds and exits at the stop',
  F2: 'Net, profit factor and one tick worse, against the bar for Live',
}

function isCheck(v: unknown): v is PromotionCheck {
  return typeof v === 'object' && v !== null && Array.isArray((v as PromotionCheck).items) && Array.isArray((v as PromotionCheck).problems)
}

function state(i: GateItem): { text: string; cls: string } {
  if (!i.hard) return { text: 'Shown only', cls: 'gate-shown' }
  return i.passed ? { text: 'Passed', cls: 'gate-passed' } : { text: 'Not yet', cls: 'gate-failed' }
}

function Items({ items }: { items: GateItem[] }) {
  return (
    <table className="grid gate">
      <thead>
        <tr>
          <th scope="col">Item</th>
          <th scope="col">Passes when</th>
          <th scope="col">Now</th>
          <th scope="col">The figures</th>
        </tr>
      </thead>
      <tbody>
        {items.map((i) => {
          const s = state(i)
          return (
            <tr key={i.id} data-testid={`gate-${i.id}`} className={s.cls}>
              <th scope="row">{i.id}</th>
              <td>{ITEM_ASKS[i.id] ?? ''}</td>
              <td>{s.text}</td>
              <td className="details">{i.detail}</td>
            </tr>
          )
        })}
      </tbody>
    </table>
  )
}

/** Everything in the way: the problems outside the gate, then each hard item that hasn't passed. */
export function blockers(c: PromotionCheck): string[] {
  return [...c.problems, ...c.items.filter((i) => i.hard && !i.passed).map((i) => `${i.id}: ${i.detail}`)]
}

export function Promote() {
  const env = useEnv()
  usePageTitle(env, 'Promote')
  const to = NEXT[env]
  if (to === null)
    return (
      <section>
        <h1>Promote</h1>
        <p>Live is the last step: there is nowhere to promote a Live bot to. Promotions start in Virtual or Paper.</p>
      </section>
    )
  // The key starts the page afresh in each environment, so nothing typed for one step is sent for another.
  return <Step key={env} from={env} to={to} />
}

function Step({ from, to }: { from: Env; to: Env }) {
  const api = useApi()
  const qc = useQueryClient()
  const [botId, setBotId] = useState('')
  const [toAccountId, setToAccountId] = useState('')
  const [botName, setBotName] = useState('')
  const [note, setNote] = useState('')
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [refusedAt, setRefusedAt] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const key = ['promotion-check', from, botId, toAccountId]
  const check = useQuery({
    queryKey: key,
    queryFn: () => {
      const q = new URLSearchParams({ from })
      if (botId !== '') q.set('botId', botId)
      if (toAccountId !== '') q.set('toAccountId', toAccountId)
      return api.get<PromotionCheck>(`/api/v1/promotions/check?${q.toString()}`)
    },
  })
  const promote = useMutation({
    mutationFn: (body: PromotionRequest) => api.post<PromotionDone>('/api/v1/promotions', body),
    onSuccess: () => {
      setPin('')
      setError(null)
      setRefusedAt(null)
      void qc.invalidateQueries({ queryKey: ['promotion-check'] })
    },
    onError: (e) => {
      // Refused on the evidence: the service sends the verdict it decided on, so show that one.
      if (e instanceof ApiError && e.problem.status === 409 && isCheck(e.body)) {
        qc.setQueryData(key, e.body)
        setRefusedAt(e.body.checkedUtc)
        setPin('')
        setError(null)
        return
      }
      const p = pinRefusal(e)
      if (p !== null) {
        if (p.clear) setPin('')
        setTimeout(() => pinBox.current?.focus(), 0)
      }
      setError(p?.text ?? describeError(e))
    },
  })

  const title = `Promote from ${ENV_NAME[from]} to ${ENV_NAME[to]}`
  if (check.isPending)
    return (
      <section>
        <h1>{title}</h1>
        <p className="quiet">Checking…</p>
      </section>
    )
  if (check.data === undefined)
    return (
      <section>
        <h1>{title}</h1>
        <ProblemNote error={check.error} />
      </section>
    )
  const c = check.data
  const done = promote.data
  const inTheWay = blockers(c)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (pin === '' || promote.isPending || !c.allowed) return
    const body: PromotionRequest = { from, pin }
    if (c.bot !== null) body.botId = c.bot.botId
    if (toAccountId !== '') body.toAccountId = toAccountId
    if (botName.trim() !== '') body.botName = botName.trim()
    if (note.trim() !== '') body.note = note.trim()
    promote.mutate(body)
  }

  return (
    <section>
      <h1>{title}</h1>
      <p className="quiet">
        A promotion makes a new {ENV_NAME[to]} bot with this bot's strategies, assignments and universe. It never copies
        limits or money, and the new bot starts flat. The service checks everything again at the moment it writes the
        record.
      </p>
      {done !== undefined && (
        <p className="verdict verdict-good" role="status" data-testid="promoted">
          Promoted: the {ENV_NAME[done.to]} bot “{done.botName}” was made with {done.assignments}{' '}
          {done.assignments === 1 ? 'strategy assignment' : 'strategy assignments'} and {done.universeEntries}{' '}
          {done.universeEntries === 1 ? 'universe entry' : 'universe entries'}. It is flat and has not started.
        </p>
      )}
      {c.bots.length > 1 && (
        <label>
          Bot
          <select value={c.bot?.botId ?? botId} onChange={(e) => setBotId(e.target.value)}>
            {c.bot === null && <option value="">Choose a bot</option>}
            {c.bots.map((b) => (
              <option key={b.botId} value={b.botId}>
                {b.name} ({b.accountName})
              </option>
            ))}
          </select>
        </label>
      )}
      {c.targets.length > 1 && (
        <label>
          {ENV_NAME[to]} account
          <select value={toAccountId} onChange={(e) => setToAccountId(e.target.value)}>
            <option value="">Choose an account</option>
            {c.targets.map((t) => (
              <option key={t.accountId} value={t.accountId}>
                {t.name}
              </option>
            ))}
          </select>
        </label>
      )}
      {done === undefined &&
        (c.allowed ? (
          <p className="verdict verdict-good" role="status" data-testid="verdict">
            {c.bot === null ? 'Nothing is in the way.' : `“${c.bot.name}” can be promoted to ${ENV_NAME[to]}: every item that must pass has passed.`}{' '}
            Checked {when(c.checkedUtc)}.
          </p>
        ) : (
          <div className="verdict verdict-bad" role="alert" data-testid="verdict">
            <p>
              {refusedAt === c.checkedUtc ? 'Refused: ' : ''}
              {c.bot === null ? 'Nothing can be promoted yet' : `“${c.bot.name}” can't be promoted to ${ENV_NAME[to]} yet`}.{' '}
              {inTheWay.length === 1 ? '1 thing is' : `${inTheWay.length} things are`} in the way. Checked {when(c.checkedUtc)}.
            </p>
            <ul>
              {inTheWay.map((b) => (
                <li key={b}>{b}</li>
              ))}
            </ul>
          </div>
        ))}
      {c.countedFromUtc !== null && <p className="quiet">Round trips and sessions count from {when(c.countedFromUtc)}.</p>}
      {c.items.length > 0 && <Items items={c.items} />}
      <div className="toolbar">
        <button type="button" onClick={() => void check.refetch()} disabled={check.isFetching}>
          {check.isFetching ? 'Checking…' : 'Check again'}
        </button>
      </div>
      {check.isError && <ProblemNote error={check.error} />}
      {done === undefined && c.allowed && c.bot !== null && (
        <form className="promote" aria-label={`Promote to ${ENV_NAME[to]}`} onSubmit={submit} noValidate>
          <label>
            Name of the {ENV_NAME[to]} bot
            <input value={botName} maxLength={100} placeholder={`${c.bot.name} (${ENV_NAME[to]})`} onChange={(e) => setBotName(e.target.value)} />
          </label>
          <label>
            Note for the record
            <input value={note} maxLength={400} onChange={(e) => setNote(e.target.value)} />
          </label>
          <label className="pin">
            Your PIN
            <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
          </label>
          <button type="submit" disabled={pin === '' || promote.isPending}>
            {promote.isPending ? 'Promoting…' : `Promote to ${ENV_NAME[to]}`}
          </button>
        </form>
      )}
      {error !== null && (
        <p className="problem" role="alert">
          {error}
        </p>
      )}
    </section>
  )
}
