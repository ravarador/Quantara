// The hold panel (Doc 5, 5.3): the holds on this environment's bot that only you can clear and that have no screen
// of their own. Each says what to look at first; clearing takes the PIN, and the bot runs again unless something
// else still holds it. A reconciliation's holds are on its page, a halt on the halt bar, and Live is armed on its own.
import { useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { ClearHoldRequest, Env, HoldsView } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from './Problem'
import { ENV_NAME } from '../env'
import { pinRefusal } from '../pin'

export const HOLDS_POLL_MS = 5_000
/** After a clear the day carries it out a moment later, so for this long the panel asks every second. */
export const HOLDS_FAST_MS = 10_000
export const HOLDS_FAST_POLL_MS = 1_000

/** What each hold is, and what to look at before you clear it. */
export const HOLD: Record<string, { name: string; check: string }> = {
  DRAWDOWN: {
    name: 'The drawdown limit',
    check:
      'The account has fallen further below its peak than the limits allow. Look over the recent trades and the limits first. Clearing it starts a new drawdown period from today’s equity.',
  },
  STOP_UNCONFIRMED: {
    name: 'A stop that wasn’t confirmed',
    check: 'A protective stop wasn’t confirmed within 10 seconds. Check at IBKR that every open position has its stop before you clear it.',
  },
  ACTOR_FAULT: {
    name: 'A fault in the account',
    check:
      'The part of the service that runs the account failed. It is cleared only once a reconciliation agrees; if one still differs, Alerts says why.',
  },
}

export function holdName(code: string): string {
  return HOLD[code]?.name ?? code
}

export function Holds({ env }: { env: Env }) {
  const api = useApi()
  const qc = useQueryClient()
  const key = ['holds', env]
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const fastUntil = useRef(0)
  const view = useQuery({
    queryKey: key,
    queryFn: () => api.get<HoldsView>(`/api/v1/env/${env}/holds`),
    refetchInterval: () => (Date.now() < fastUntil.current ? HOLDS_FAST_POLL_MS : HOLDS_POLL_MS),
  })
  const clear = useMutation({
    mutationFn: (hold: string) => api.post<HoldsView>(`/api/v1/env/${env}/holds/clear`, { pin, hold } satisfies ClearHoldRequest),
    onSuccess: (v, hold) => {
      qc.setQueryData(key, v)
      // The answer is how things stood when the day was asked; the hold leaves the list a moment later.
      fastUntil.current = Date.now() + HOLDS_FAST_MS
      void qc.invalidateQueries({ queryKey: key })
      setError(null)
      setPin('')
      setDone(
        `Asked the bot to clear ${holdName(hold).toLowerCase()}. It leaves this list within a few seconds; if the bot refuses, Alerts says why.`,
      )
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

  const v = view.data
  return (
    <section aria-label="Holds">
      <h2>Holds only you can clear</h2>
      {view.isPending ? (
        <p className="quiet">Loading…</p>
      ) : v === undefined ? (
        <ProblemNote error={view.error} />
      ) : !v.running ? (
        <p data-testid="holds-state">{ENV_NAME[env]}’s trading day isn’t running, so nothing holds its bot here now.</p>
      ) : v.holds.length === 0 ? (
        <p data-testid="holds-state">Nothing holds the {ENV_NAME[env]} bot that you need to clear here.</p>
      ) : (
        <>
          <p className="verdict verdict-bad" data-testid="holds-state">
            The {ENV_NAME[env]} bot opens nothing until you clear {v.holds.length === 1 ? 'this' : 'these'}.
          </p>
          <ul className="holds">
            {v.holds.map((h) => (
              <li key={h} data-testid={`hold-${h}`}>
                <strong>{holdName(h)}.</strong> {HOLD[h]?.check ?? ''}{' '}
                <button
                  type="button"
                  aria-label={`Clear ${holdName(h).toLowerCase()}`}
                  onClick={() => clear.mutate(h)}
                  disabled={pin === '' || clear.isPending}
                >
                  Clear it and let the bot run
                </button>
              </li>
            ))}
          </ul>
          <label className="pin">
            Your PIN, to clear a hold
            <input
              ref={pinBox}
              type="password"
              inputMode="numeric"
              autoComplete="off"
              value={pin}
              onChange={(e) => setPin(e.target.value)}
            />
          </label>
        </>
      )}
      {done !== null && (
        <p role="status" data-testid="holds-done">
          {done}
        </p>
      )}
      {error !== null && (
        <p className="problem" role="alert">
          {error}
        </p>
      )}
    </section>
  )
}
