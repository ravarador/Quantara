// Settings → Cash plan (Doc 5, 5.11; Doc 8, 8.10): the USD a Paper or Live account should hold before the open.
// When the account holds USD 1,000 or more less than this, the trading day converts CAD to USD in one USD.CAD
// order between 8:30 and 8:55 New York time. 0 turns it off. Changing it takes the PIN. Virtual has none: its
// simulator converts at each entry.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { CashPlanView, Env } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { pinRefusal } from '../pin'
import { describeError, ProblemNote } from './Problem'

export const CASH_PLAN_POLL_MS = 30_000
const MAX_USD = 10_000_000

const key = (env: Env) => ['cash-plan', env] as const

/** What is wrong with what you typed, if anything: whole dollars from 0 to ten million. */
export function amountProblem(text: string): string | null {
  const t = text.trim().replaceAll(',', '')
  if (!/^\d+$/.test(t)) return 'Enter whole US dollars, such as 30000. 0 turns the cash plan off.'
  if (Number(t) > MAX_USD) return 'That is more than USD 10,000,000.'
  return null
}

function usd(text: string): string {
  return `USD ${Number(text).toLocaleString('en-US')}`
}

export function CashPlan({ env }: { env: Exclude<Env, 'virtual'> }) {
  const api = useApi()
  const qc = useQueryClient()
  const q = useQuery({
    queryKey: key(env),
    queryFn: () => api.get<CashPlanView>(`/api/v1/env/${env}/cash-plan`),
    refetchInterval: CASH_PLAN_POLL_MS,
  })
  const [editing, setEditing] = useState(false)
  const [amount, setAmount] = useState('')
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [message, setMessage] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const save = useMutation({
    mutationFn: (v: { usdAmount: string; pin: string }) => api.put<CashPlanView>(`/api/v1/env/${env}/cash-plan`, v),
    onSuccess: (view) => {
      qc.setQueryData(key(env), view)
      setEditing(false)
      setAmount('')
      setPin('')
      setError(null)
      setMessage(
        view.usdAmount === '0' ? 'Saved. The cash plan is off.' : `Saved. The account aims to hold ${usd(view.usdAmount)} before the open.`,
      )
    },
    onError: (e) => {
      setMessage(null)
      const p = pinRefusal(e)
      if (p !== null) {
        if (p.clear) setPin('')
        setTimeout(() => pinBox.current?.focus(), 0)
      }
      setError(p?.text ?? describeError(e))
    },
  })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (save.isPending) return
    const problem = amountProblem(amount)
    if (problem !== null) {
      setMessage(null)
      setError(problem)
      return
    }
    if (pin === '') {
      setMessage(null)
      setError('Enter your PIN to change the cash plan.')
      setTimeout(() => pinBox.current?.focus(), 0)
      return
    }
    save.mutate({
      usdAmount: String(Number(amount.trim().replaceAll(',', ''))),
      pin,
    })
  }

  let body
  if (q.isPending) body = <p className="quiet">Loading…</p>
  else if (q.isError) body = <ProblemNote error={q.error} />
  else
    body = (
      <>
        <p data-testid="cash-plan-state">
          {q.data.usdAmount === '0'
            ? 'Off: no USD.CAD order is sent. Entries spend only the USD the account holds.'
            : `The account aims to hold ${usd(q.data.usdAmount)} before the open.`}
        </p>
        {!editing ? (
          <button
            type="button"
            onClick={() => {
              setEditing(true)
              setMessage(null)
              setError(null)
            }}
          >
            Change the amount
          </button>
        ) : (
          <form aria-label="Cash plan" onSubmit={submit} noValidate>
            <label>
              USD to hold before the open
              <input
                inputMode="numeric"
                autoComplete="off"
                placeholder={q.data.usdAmount}
                value={amount}
                onChange={(e) => setAmount(e.target.value)}
              />
            </label>
            <label className="pin">
              Your PIN
              <input
                ref={pinBox}
                type="password"
                inputMode="numeric"
                autoComplete="off"
                value={pin}
                onChange={(e) => setPin(e.target.value)}
              />
            </label>
            <button type="submit" disabled={save.isPending}>
              Save
            </button>
            <button
              type="button"
              onClick={() => {
                setEditing(false)
                setAmount('')
                setPin('')
                setError(null)
              }}
            >
              Cancel
            </button>
          </form>
        )}
      </>
    )
  return (
    <section className="cash-plan" aria-label="Cash plan">
      <h2>Cash plan</h2>
      <p className="quiet">
        When the account holds USD 1,000 or more less than this, one USD.CAD order converts CAD to USD between 8:30 and 8:55 New York time:
        the amount short, at least USD 25,000 when your CAD allows, never more than this amount. It is re-priced once after a minute and
        cancelled after five. 0 turns it off.
      </p>
      {body}
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      {message !== null && <p role="status">{message}</p>}
    </section>
  )
}
