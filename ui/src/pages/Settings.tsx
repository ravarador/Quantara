// Settings: each account's risk limits (Doc 7, 7.7; RISK-5), then the Telegram chat and the secrets all three
// environments share (Doc 10, 10.3 and 10.9). Lowering a limit applies at once and needs no PIN, even while PIN actions are locked. Raising one in Paper or
// Live takes the PIN and waits 15 minutes and 5 seconds by the database's clock; a change that does both lowers now
// and raises when the wait ends. A change that waits shows with its countdown, and any new change replaces it. Live
// asks once more before it saves (ENV-7).
import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { AccountLimits, Env, LimitField, LimitSet, LimitsSaved, LimitsView, LimitValues } from '../api/types.gen'
import { ApiError, isProblem } from '../api/client'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from '../components/Problem'
import { CashPlan } from '../components/CashPlan'
import { Secrets } from '../components/Secrets'
import { Simulator } from '../components/Simulator'
import { Telegram } from '../components/Telegram'
import { ENV_NAME } from '../env'
import { duration, when } from '../format'
import { draftOf, edits, emptyDraft, problemWith, valueText, type Draft, type Edit, type LimitKey } from '../limits'
import { useEnv, usePageTitle } from '../page'

/** How often the page asks again, so a change made elsewhere shows. */
export const LIMITS_POLL_MS = 30_000

export function Settings() {
  const env = useEnv()
  usePageTitle(env, 'Settings')
  const api = useApi()
  const q = useQuery({
    queryKey: ['limits', env],
    queryFn: () => api.get<LimitsView>(`/api/v1/env/${env}/limits`),
    refetchInterval: LIMITS_POLL_MS,
  })
  return (
    <section className="settings">
      <h1>{ENV_NAME[env]} settings</h1>
      <h2>Risk limits</h2>
      <p className="quiet">
        {env === 'virtual'
          ? 'Every change applies at once. Virtual never sends an order to IBKR, so its limits can be looser.'
          : 'Lowering a limit applies at once. Raising one takes your PIN and waits 15 minutes and 5 seconds; a change that does both lowers now and raises when the wait ends.'}
      </p>
      {q.isPending ? (
        <p className="quiet">Loading…</p>
      ) : q.isError ? (
        <ProblemNote error={q.error} />
      ) : q.data.accounts.length === 0 ? (
        <p>{ENV_NAME[env]} has no account yet, so there are no limits to set.</p>
      ) : (
        q.data.accounts.map((a) => <AccountForm key={a.accountId} env={env} view={q.data} account={a} fetchedAt={q.dataUpdatedAt} />)
      )}
      {env !== 'virtual' && <CashPlan env={env} />}
      {env === 'virtual' && <Simulator />}
      <Telegram />
      <Secrets />
    </section>
  )
}

/** The database's clock now, from when the page last heard it. */
function dbNow(view: LimitsView, fetchedAt: number): number {
  return Date.parse(view.dbNowUtc) + (Date.now() - fetchedAt)
}

function savedText(s: LimitsSaved): string {
  if (!s.coolingOff) {
    return s.replacedPending ? 'Saved. It applies now, and the change that was waiting no longer applies.' : 'Saved. It applies now.'
  }
  const now = s.tightened.length > 0 ? 'The lowerings apply now; the' : 'The'
  return `Saved. ${now} raises apply at ${when(s.effectiveFromUtc)}, after the 15-minute wait.`
}

/** The ISO time in a PIN_LOCKED refusal's detail ("Locked until 2026-11-30T15:15:00Z"). */
function lockedUntil(e: ApiError): string | null {
  return /(\d{4}-\d\d-\d\dT[\d:.]+Z)/.exec(e.problem.detail ?? '')?.[1] ?? null
}

function AccountForm({ env, view, account, fetchedAt }: { env: Env; view: LimitsView; account: AccountLimits; fetchedAt: number }) {
  const api = useApi()
  const qc = useQueryClient()
  const effective = account.effective?.values ?? null
  const start = (): Draft =>
    effective !== null ? draftOf(effective) : account.defaults !== null ? draftOf(account.defaults) : emptyDraft(view.fields)
  const [draft, setDraft] = useState<Draft>(start)
  const [dirty, setDirty] = useState(false)
  const [reason, setReason] = useState('')
  const [pin, setPin] = useState('')
  const [pinAsked, setPinAsked] = useState(false)
  const [confirming, setConfirming] = useState(false)
  const [refused, setRefused] = useState<string[]>([])
  const [message, setMessage] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)

  // A change that started, or one saved elsewhere, moves the limits in effect: an untouched form follows them.
  const effectiveId = account.effective?.limitSetId ?? null
  useEffect(() => {
    if (!dirty) setDraft(start())
    // Only when the set in effect is another one, not on every render.
  }, [effectiveId])

  const broker = env !== 'virtual'
  const changes = edits(view.fields, effective, draft)
  const problems = view.fields.map((f) => [f.key, problemWith(f, draft[f.key as LimitKey])] as const).filter(([, p]) => p !== null)
  const raises = changes.filter((c) => c.way === 'raise')
  const needsPin = broker && (raises.length > 0 || effective === null)
  const showPin = needsPin || pinAsked

  const refresh = () => qc.invalidateQueries({ queryKey: ['limits', env] })
  const save = useMutation({
    mutationFn: (body: { changes: Partial<LimitValues>; reason?: string; pin?: string }) =>
      api.post<LimitsSaved>(`/api/v1/env/${env}/limits`, { accountId: account.accountId, ...body }),
    onSuccess: (saved, body) => {
      const cancelled = Object.keys(body.changes).length === 0
      setMessage(cancelled ? 'Cancelled the waiting change. The limits in effect stay as they are.' : savedText(saved))
      setError(null)
      setRefused([])
      setPin('')
      setPinAsked(false)
      setReason('')
      setConfirming(false)
      setDirty(false)
      // The form shows what is in effect now: the set that started now, or what was in effect before a raise alone.
      const nowSet: LimitSet | undefined = saved.coolingOff ? (saved.sets.length > 1 ? saved.sets[0] : undefined) : saved.sets[0]
      setDraft(nowSet !== undefined ? draftOf(nowSet.values) : start())
      void refresh()
    },
    onError: (e) => {
      setMessage(null)
      setConfirming(false)
      if (isProblem(e, 'PIN_REQUIRED')) {
        setPinAsked(true)
        setError('This change raises a limit, so it needs your PIN.')
        setTimeout(() => pinBox.current?.focus(), 0)
      } else if (isProblem(e, 'PIN_INVALID')) {
        setPin('')
        setError('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
        setTimeout(() => pinBox.current?.focus(), 0)
      } else if (isProblem(e, 'PIN_LOCKED')) {
        const until = lockedUntil(e)
        setPin('')
        setError(
          `PIN actions are locked${until === null ? '' : ` until ${when(until)}`} after 5 wrong PINs. You can still lower limits.`,
        )
      } else if (isProblem(e, 'VALIDATION')) {
        setRefused(e.problem.fields ?? [])
        setError(e.problem.detail ?? e.problem.title)
      } else {
        setError(describeError(e))
      }
      void refresh()
    },
  })

  const edit = (key: LimitKey, v: string | boolean) => {
    setDraft((d) => ({ ...d, [key]: v }))
    setDirty(true)
    setRefused((r) => r.filter((k) => k !== key))
    setMessage(null)
    setConfirming(false)
  }

  const send = () => {
    const body: { changes: Partial<LimitValues>; reason?: string; pin?: string } = {
      changes: Object.fromEntries(changes.map((c) => [c.key, c.is])) as Partial<LimitValues>,
    }
    if (reason.trim() !== '') body.reason = reason.trim()
    if (showPin && pin !== '') body.pin = pin
    save.mutate(body)
  }

  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (changes.length === 0 || problems.length > 0 || save.isPending) return
    // Live asks once more: its limits guard real money (ENV-7).
    if (env === 'live' && !confirming) {
      setConfirming(true)
      return
    }
    send()
  }

  const cancelWaiting = () => save.mutate({ changes: {} })

  return (
    <div className="limits-account" data-testid={`limits-${account.accountId}`}>
      <h3>{account.accountName}</h3>
      {account.pending.map((p) => (
        <Waiting key={p.limitSetId} set={p} view={view} effective={effective} fetchedAt={fetchedAt} onDone={refresh} onCancel={cancelWaiting} busy={save.isPending} />
      ))}
      {effective === null && (
        <p className="problem">
          This account has no limits yet, so the engine refuses every entry. Set all 17 to start
          {account.defaults !== null ? '; the form holds Doc 7’s defaults for its starting capital.' : '.'}
          {broker && ' A first set takes your PIN and applies at once.'}
        </p>
      )}
      <form aria-label={`Limits of ${account.accountName}`} onSubmit={submit} noValidate>
        <table className="grid limits">
          <thead>
            <tr>
              <th>Limit</th>
              <th className="number">In effect</th>
              <th>New value</th>
              <th>What the change does</th>
            </tr>
          </thead>
          <tbody>
            {view.fields.map((f) => (
              <LimitRow
                key={f.key}
                field={f}
                broker={broker}
                effective={effective}
                value={draft[f.key as LimitKey]}
                change={changes.find((c) => c.key === f.key)}
                problem={problemWith(f, draft[f.key as LimitKey]) ?? (refused.includes(f.key) ? 'The service refused this value' : null)}
                onChange={(v) => edit(f.key as LimitKey, v)}
              />
            ))}
          </tbody>
        </table>
        <label className="reason">
          Reason (optional, kept with the change)
          <input value={reason} maxLength={400} onChange={(e) => setReason(e.target.value)} />
        </label>
        <p className="summary" data-testid="limits-summary">
          {summary(changes, broker, effective === null, view.coolingOffMs)}
        </p>
        {account.pending.length > 0 && changes.length > 0 && (
          <p className="warn">Saving this replaces the change that is waiting.</p>
        )}
        {showPin && (
          <label className="pin">
            Your PIN
            <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
          </label>
        )}
        {confirming ? (
          <div className="confirm" role="alertdialog" aria-label="Confirm the Live change">
            <p>
              <strong>Change Live’s limits?</strong> Live trades real money at IBKR.
            </p>
            <button type="button" className="danger" onClick={send} disabled={save.isPending}>
              Yes, change Live’s limits
            </button>
            <button type="button" onClick={() => setConfirming(false)}>
              Go back
            </button>
          </div>
        ) : (
          <button type="submit" disabled={changes.length === 0 || problems.length > 0 || save.isPending || (showPin && pin === '')}>
            {save.isPending ? 'Saving…' : 'Save changes'}
          </button>
        )}
        {message !== null && (
          <p className="verdict verdict-good" role="status">
            {message}
          </p>
        )}
        {error !== null && (
          <p className="problem" role="alert">
            {error}
          </p>
        )}
      </form>
    </div>
  )
}

function summary(changes: Edit[], broker: boolean, first: boolean, coolingOffMs: number): string {
  if (first) return `A first set of all 17 limits. It applies at once${broker ? ' and takes your PIN' : ''}.`
  if (changes.length === 0) return 'No changes yet.'
  const raises = changes.filter((c) => c.way === 'raise').length
  const lowers = changes.length - raises
  const parts: string[] = []
  if (lowers > 0) parts.push(`${lowers === 1 ? '1 lowers' : `${lowers} lower`} risk and ${lowers === 1 ? 'applies' : 'apply'} now`)
  if (raises > 0) {
    parts.push(
      broker
        ? `${raises === 1 ? '1 raises' : `${raises} raise`} risk, ${raises === 1 ? 'needs' : 'need'} your PIN and ${raises === 1 ? 'waits' : 'wait'} ${duration(coolingOffMs)}`
        : `${raises === 1 ? '1 raises' : `${raises} raise`} risk and ${raises === 1 ? 'applies' : 'apply'} now`,
    )
  }
  return `${changes.length === 1 ? '1 change' : `${changes.length} changes`}: ${parts.join('; ')}.`
}

function LimitRow({
  field,
  broker,
  effective,
  value,
  change,
  problem,
  onChange,
}: {
  field: LimitField
  broker: boolean
  effective: LimitValues | null
  value: string | boolean
  change: Edit | undefined
  problem: string | null
  onChange: (v: string | boolean) => void
}) {
  const id = `limit-${field.key}`
  const key = field.key as LimitKey
  const what =
    change?.way === 'raise' ? (broker ? 'Raises risk: waits 15 min' : 'Raises risk') : change?.way === 'lower' ? 'Lowers risk: applies now' : ''
  return (
    <tr data-testid={id} className={change?.way === 'raise' ? 'raise' : change?.way === 'lower' ? 'lower' : undefined}>
      <th scope="row">
        <label htmlFor={id}>{field.label}</label>
        {field.unit !== null && <span className="quiet"> ({field.unit})</span>}
        {field.note !== null && <div className="quiet note">{field.note}</div>}
      </th>
      <td className="number">{effective === null ? '—' : valueText(field, effective[key])}</td>
      <td>
        {field.kind === 'flag' ? (
          <input id={id} type="checkbox" checked={value === true} onChange={(e) => onChange(e.target.checked)} />
        ) : (
          <input
            id={id}
            className="value"
            inputMode={field.kind === 'count' ? 'numeric' : 'decimal'}
            value={String(value)}
            aria-invalid={problem !== null}
            aria-describedby={problem !== null ? `${id}-problem` : undefined}
            onChange={(e) => onChange(e.target.value)}
          />
        )}
        {problem !== null && (
          <div className="problem field-problem" id={`${id}-problem`}>
            {problem}
          </div>
        )}
      </td>
      <td className="change">{what}</td>
    </tr>
  )
}

function Waiting({
  set,
  view,
  effective,
  fetchedAt,
  onDone,
  onCancel,
  busy,
}: {
  set: LimitSet
  view: LimitsView
  effective: LimitValues | null
  fetchedAt: number
  onDone: () => void
  onCancel: () => void
  busy: boolean
}) {
  const starts = Date.parse(set.effectiveFromUtc)
  const [left, setLeft] = useState(() => starts - dbNow(view, fetchedAt))
  useEffect(() => {
    const t = setInterval(() => setLeft(starts - dbNow(view, fetchedAt)), 1000)
    return () => clearInterval(t)
  }, [starts, view, fetchedAt])
  const done = left <= 0
  // Once, when the countdown ends: the set has started, so the page asks for the limits in effect again.
  const onDoneNow = useRef(onDone)
  onDoneNow.current = onDone
  useEffect(() => {
    if (done) onDoneNow.current()
  }, [done])
  const moves = edits(view.fields, effective, draftOf(set.values))
  return (
    <div className="pending" role="note" data-testid="pending">
      <p>
        <strong>A change is waiting.</strong> It applies at {when(set.effectiveFromUtc)}
        {done ? ', any moment now.' : ` (in ${duration(left)}).`}
      </p>
      <ul>
        {moves.map((m) => (
          <li key={m.key}>
            {m.field.label}: {valueText(m.field, m.was)} → {valueText(m.field, m.is)}
          </li>
        ))}
      </ul>
      <p className="quiet">Saving any new change replaces it.</p>
      <button type="button" onClick={onCancel} disabled={busy}>
        Cancel the waiting change
      </button>
    </div>
  )
}
