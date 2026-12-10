// The reconciliation page (Doc 5, 5.3; Doc 8, 8.8): how a Paper or Live account stands against IBKR, the differences
// still open first, and where you settle what the platform won't settle itself: resolve a difference, mark shares as
// yours, take IBKR's cash figure, say an order of yours is gone, and let the bot run again. Asking for a check needs
// no PIN; everything else takes it. Virtual has no page: its account is simulated, with no broker to check it against.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type {
  ClearOrderBlockRequest,
  Env,
  MarkHoldingRequest,
  ReconCheck,
  ReconciliationView,
  ReconDifference,
  ReconPinRequest,
  ResolveDifferenceRequest,
} from '../api/types.gen'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { groupDigits, when } from '../format'
import { useEnv, usePageTitle } from '../page'
import { pinRefusal } from '../pin'
import { StockLink } from '../components/StockLink'

export const RECON_POLL_MS = 5_000
/** After an action the day carries it out a moment later, so for this long the page asks every second. */
export const RECON_FAST_MS = 10_000
export const RECON_FAST_POLL_MS = 1_000

const KIND: Record<string, string> = {
  POSITION: 'Shares',
  CASH: 'Cash',
  OPEN_ORDER: 'Open order',
  EXECUTION: 'Fill',
  PROTECTION: 'Stop',
}

const WHY: Record<string, string> = {
  STARTUP: 'At the start',
  RECONNECT: 'After a reconnect',
  PERIODIC: 'On the clock, every 5 minutes',
  EOD: 'At the close',
  RESUME: 'After a resume',
  MANUAL: 'Asked for',
}

/** What a check came to, in words. */
export function resultWords(c: ReconCheck): string {
  if (c.result === 'OK') return 'Agrees with IBKR'
  if (c.result === 'MISMATCH') return c.diffCount === 0 ? 'Differs, as already listed' : c.diffCount === 1 ? 'Differs: 1 new difference' : `Differs: ${c.diffCount} new differences`
  if (c.result === 'FAILED') return 'IBKR couldn’t be read'
  return 'Not finished'
}

/** How the day stands, for the line at the top. */
export function standing(env: Env, v: ReconciliationView): { text: string; waits: boolean } {
  const name = ENV_NAME[env]
  if (!v.running)
    return {
      text: `${name}’s trading day isn’t running, so nothing can be checked against IBKR now. What you resolve or mark here is read when it starts.`,
      waits: false,
    }
  if (v.mismatch && v.unexpected) return { text: `The ${name} bot is waiting for you: a check found a difference, and shares or a fill that none of its orders explains.`, waits: true }
  if (v.mismatch) return { text: `The ${name} bot is waiting for you: a check found a difference.`, waits: true }
  if (v.unexpected) return { text: `The ${name} bot is waiting for you: a check found shares or a fill that none of its orders explains.`, waits: true }
  return { text: `${name}’s trading day is running, and nothing here waits for you.`, waits: false }
}

type Act =
  | { kind: 'check' }
  | { kind: 'resolve'; diffId: string; note: string }
  | { kind: 'hold'; symbol: string; qty: string; note: string }
  | { kind: 'cash' }
  | { kind: 'clear'; symbol: string }
  | { kind: 'resume' }

const DONE: Record<Act['kind'], string> = {
  check: 'Asked for a check. Its result shows in the list of checks within a few seconds.',
  resolve: 'Resolved. The next check runs now, and writes the difference down again if IBKR still shows it.',
  hold: 'Saved. The next check runs now and counts those shares as yours.',
  cash: 'Taking IBKR’s figure. The next check runs now and should agree; resolve the cash difference once it does.',
  clear: 'Cleared. The next check runs now, and blocks the stock again if your order is still there.',
  resume: 'Asked the bot to run again. If IBKR still shows what stopped it, the next check stops it again.',
}

export function Reconciliation() {
  const env = useEnv()
  usePageTitle(env, 'Reconciliation')
  if (env === 'virtual')
    return (
      <section>
        <h1>Virtual reconciliation</h1>
        <p>
          Virtual has no reconciliation with IBKR: its account is simulated, so there is no broker to check it against. The page is under Paper and
          Live, where IBKR holds the shares and the cash.
        </p>
      </section>
    )
  // The key starts the page afresh in each environment, so nothing typed for Paper is sent for Live.
  return <Screen key={env} env={env} />
}

function Screen({ env }: { env: Env }) {
  const api = useApi()
  const qc = useQueryClient()
  const base = `/api/v1/env/${env}/reconciliation`
  const key = ['reconciliation', env]
  const [pin, setPin] = useState('')
  const [notes, setNotes] = useState<Record<string, string>>({})
  const [symbol, setSymbol] = useState('')
  const [qty, setQty] = useState('')
  const [note, setNote] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const fastUntil = useRef(0)
  const view = useQuery({
    queryKey: key,
    queryFn: () => api.get<ReconciliationView>(base),
    refetchInterval: () => (Date.now() < fastUntil.current ? RECON_FAST_POLL_MS : RECON_POLL_MS),
  })
  const act = useMutation({
    mutationFn: (a: Act) => {
      switch (a.kind) {
        case 'check':
          return api.post<ReconciliationView>(`${base}/check`)
        case 'resolve':
          return api.post<ReconciliationView>(`${base}/differences/${a.diffId}/resolve`, { pin, note: a.note } satisfies ResolveDifferenceRequest)
        case 'hold': {
          const body: MarkHoldingRequest = { pin, symbol: a.symbol, qty: a.qty }
          if (a.note !== '') body.note = a.note
          return api.post<ReconciliationView>(`${base}/holdings`, body)
        }
        case 'cash':
          return api.post<ReconciliationView>(`${base}/cash`, { pin } satisfies ReconPinRequest)
        case 'clear':
          return api.post<ReconciliationView>(`${base}/order-block/clear`, { pin, symbol: a.symbol } satisfies ClearOrderBlockRequest)
        case 'resume':
          return api.post<ReconciliationView>(`${base}/resume`, { pin } satisfies ReconPinRequest)
      }
    },
    onSuccess: (v, a) => {
      qc.setQueryData(key, v)
      // The answer is how things stood when the day was asked; what it did about it shows a moment later.
      fastUntil.current = Date.now() + RECON_FAST_MS
      void qc.invalidateQueries({ queryKey: key })
      setError(null)
      setDone(DONE[a.kind])
      if (a.kind !== 'check') setPin('')
      if (a.kind === 'resolve') setNotes((n) => ({ ...n, [a.diffId]: '' }))
      if (a.kind === 'hold' && a.symbol === symbol.trim()) {
        setSymbol('')
        setQty('')
        setNote('')
      }
    },
    onError: (e) => {
      setDone(null)
      const p = pinRefusal(e)
      if (p !== null) {
        if (p.clear) setPin('')
        setTimeout(() => pinBox.current?.focus(), 0)
      }
      setError(p?.text ?? describeError(e))
    },
  })

  const title = `${ENV_NAME[env]} reconciliation`
  if (view.isPending)
    return (
      <section>
        <h1>{title}</h1>
        <p className="quiet">Loading…</p>
      </section>
    )
  if (view.data === undefined)
    return (
      <section>
        <h1>{title}</h1>
        <ProblemNote error={view.error} />
      </section>
    )
  const v = view.data
  const s = standing(env, v)
  const busy = act.isPending
  const noPin = pin === ''
  const mark = (e: FormEvent) => {
    e.preventDefault()
    if (noPin || busy || symbol.trim() === '' || qty.trim() === '') return
    act.mutate({ kind: 'hold', symbol: symbol.trim(), qty: qty.trim(), note: note.trim() })
  }
  const hasCash = v.differences.some((d) => d.kind === 'CASH')

  return (
    <section>
      <h1>{title}</h1>
      <p className="quiet">
        The service checks the {ENV_NAME[env]} account against IBKR at every start, every 5 minutes, after a reconnect and at the close. What it can’t
        settle itself waits here for you.
      </p>
      <p className={`verdict ${s.waits ? 'verdict-bad' : 'verdict-good'}`} role="status" data-testid="standing">
        {s.text}
      </p>
      <p data-testid="account">
        {v.account === null ? `${ENV_NAME[env]} has no account yet.` : `Account: ${v.account.name}${v.account.brokerCode === null ? '' : ` (${v.account.brokerCode} at IBKR)`}.`}
      </p>
      <div className="toolbar">
        <button type="button" onClick={() => act.mutate({ kind: 'check' })} disabled={busy || !v.running}>
          Check now
        </button>
        <label className="pin">
          Your PIN, for everything here but Check now
          <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
        </label>
      </div>
      {done !== null && (
        <p role="status" data-testid="done">
          {done}
        </p>
      )}
      {error !== null && (
        <p className="problem" role="alert">
          {error}
        </p>
      )}
      {view.isError && <ProblemNote error={view.error} />}

      <h2>Open differences</h2>
      {v.differences.length === 0 ? (
        <p data-testid="no-differences">No difference is open.</p>
      ) : (
        <table className="grid" aria-label="Open differences">
          <thead>
            <tr>
              <th scope="col">Found</th>
              <th scope="col">What</th>
              <th scope="col">The books say</th>
              <th scope="col">IBKR says</th>
              <th scope="col">What you found and did</th>
            </tr>
          </thead>
          <tbody>
            {v.differences.map((d) => (
              <Difference
                key={d.diffId}
                d={d}
                note={notes[d.diffId] ?? ''}
                setNote={(text) => setNotes((n) => ({ ...n, [d.diffId]: text }))}
                disabled={noPin || busy}
                resolve={(text) => act.mutate({ kind: 'resolve', diffId: d.diffId, note: text })}
              />
            ))}
          </tbody>
        </table>
      )}
      {hasCash && (
        <p data-testid="cash">
          If IBKR’s cash figure is the right one, the books can take it: one more row in the cash ledger for the gap.{' '}
          <button type="button" onClick={() => act.mutate({ kind: 'cash' })} disabled={noPin || busy || !v.running}>
            Take IBKR’s figure
          </button>
        </p>
      )}
      {(v.mismatch || v.unexpected) && (
        <p data-testid="resume">
          Once what the check found is settled, the bot may run again.{' '}
          <button type="button" onClick={() => act.mutate({ kind: 'resume' })} disabled={noPin || busy}>
            Let the bot run again
          </button>
        </p>
      )}

      {v.blockedByYourOrders.length > 0 && (
        <>
          <h2>Stocks waiting on an order of yours</h2>
          <p className="quiet">IBKR holds an order for each of these that the bot didn’t place, so the bot opens nothing in them. Cancel the order at IBKR, then clear it here.</p>
          <ul data-testid="blocked">
            {v.blockedByYourOrders.map((sym) => (
              <li key={sym}>
                {sym}{' '}
                <button type="button" aria-label={`My order for ${sym} is gone`} onClick={() => act.mutate({ kind: 'clear', symbol: sym })} disabled={noPin || busy}>
                  My order is gone
                </button>
              </li>
            ))}
          </ul>
        </>
      )}

      <h2>Shares that are yours</h2>
      <p className="quiet">Shares you hold yourself in this account. The bot leaves them alone, and a check expects IBKR to hold them beside the bot’s own.</p>
      {v.holdings.length === 0 ? (
        <p data-testid="no-holdings">None are marked.</p>
      ) : (
        <table className="grid" aria-label="Shares that are yours">
          <thead>
            <tr>
              <th scope="col">Stock</th>
              <th scope="col" className="number">
                Shares
              </th>
              <th scope="col">Note</th>
              <th scope="col">Marked</th>
              <th scope="col" />
            </tr>
          </thead>
          <tbody>
            {v.holdings.map((h) => (
              <tr key={h.symbol} data-testid={`holding-${h.symbol}`}>
                <th scope="row">
                  <StockLink env={env} stock={h} />
                </th>
                <td className="number">{groupDigits(h.qty)}</td>
                <td>{h.note ?? ''}</td>
                <td>
                  {when(h.markedUtc)} by {h.markedBy}
                </td>
                <td>
                  <button type="button" aria-label={`No ${h.symbol} shares are mine any more`} onClick={() => act.mutate({ kind: 'hold', symbol: h.symbol, qty: '0', note: '' })} disabled={noPin || busy}>
                    None any more
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <form className="toolbar" aria-label="Mark shares as yours" onSubmit={mark} noValidate>
        <label>
          Stock
          <input value={symbol} maxLength={32} onChange={(e) => setSymbol(e.target.value)} />
        </label>
        <label>
          Shares that are yours
          <input value={qty} inputMode="decimal" onChange={(e) => setQty(e.target.value)} />
        </label>
        <label>
          Note
          <input value={note} maxLength={400} onChange={(e) => setNote(e.target.value)} />
        </label>
        <button type="submit" disabled={noPin || busy || symbol.trim() === '' || qty.trim() === ''}>
          Mark as mine
        </button>
      </form>

      <h2>The last checks</h2>
      {v.checks.length === 0 ? (
        <p data-testid="no-checks">No check has run yet.</p>
      ) : (
        <table className="grid" aria-label="The last checks">
          <thead>
            <tr>
              <th scope="col">When</th>
              <th scope="col">Why</th>
              <th scope="col">Result</th>
            </tr>
          </thead>
          <tbody>
            {v.checks.map((c) => (
              <tr key={c.runId} data-testid="check">
                <td>{when(c.startedUtc)}</td>
                <td>{WHY[c.trigger] ?? c.trigger}</td>
                <td>{resultWords(c)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  )
}

function Difference({
  d,
  note,
  setNote,
  disabled,
  resolve,
}: {
  d: ReconDifference
  note: string
  setNote: (text: string) => void
  disabled: boolean
  resolve: (note: string) => void
}) {
  const what = `${KIND[d.kind] ?? d.kind}${d.symbol === null ? '' : `, ${d.symbol}`}`
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (disabled || note.trim() === '') return
    resolve(note.trim())
  }
  return (
    <tr data-testid={`difference-${d.diffId}`}>
      <td>{when(d.foundUtc)}</td>
      <th scope="row">{what}</th>
      <td>{d.expected}</td>
      <td>{d.actual}</td>
      <td>
        <form onSubmit={submit} aria-label={`Resolve: ${what}`} noValidate>
          <input aria-label={`What you found and did: ${what}`} value={note} maxLength={400} onChange={(e) => setNote(e.target.value)} />{' '}
          <button type="submit" disabled={disabled || note.trim() === ''}>
            Resolve
          </button>
        </form>
      </td>
    </tr>
  )
}
