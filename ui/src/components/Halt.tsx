// The emergency stop on every page (Doc 4, 4.3; RISK-4): the header's Halt button, and the banner while a halt stops
// this environment's entries. Halting needs no PIN and works while PIN actions are locked or the database is away;
// resuming takes the PIN. Telegram's /halt shows here too, and only the dashboard can resume.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { Env, HaltScope, HaltsView } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ENV_NAME } from '../env'
import { when } from '../format'
import { ACTOR_TEXT, HALTS, haltOn, SCOPE_TEXT, useHalts } from '../halts'
import { pinRefusal } from '../pin'
import { describeError, ProblemNote } from './Problem'

/** The reasons the service writes itself, which the banner's words already say. */
const PLAIN_REASONS = ['Halted from the dashboard', '/halt from Telegram']

function useSaved() {
  const qc = useQueryClient()
  return (view: HaltsView) => {
    qc.setQueryData(HALTS, view)
    // The health page's entries gate says why it is closed.
    void qc.invalidateQueries({ queryKey: ['status'] })
  }
}

export function HaltControl({ env }: { env: Env }) {
  const api = useApi()
  const saved = useSaved()
  const halts = useHalts()
  const [open, setOpen] = useState(false)
  const [reason, setReason] = useState('')
  const close = () => {
    setOpen(false)
    setReason('')
    halt.reset()
  }
  const halt = useMutation({
    mutationFn: (scope: HaltScope) =>
      api.post<HaltsView>('/api/v1/halts', reason.trim() === '' ? { scope } : { scope, reason: reason.trim() }),
    onSuccess: (view) => {
      saved(view)
      setOpen(false)
      setReason('')
    },
  })
  const all = halts.data?.halts.some((h) => h.scope === 'all') ?? false
  const here = haltOn(halts.data, env) !== null
  return (
    <div className="halt-control">
      <button type="button" className="danger" aria-expanded={open} aria-controls="halt-panel" onClick={() => (open ? close() : setOpen(true))}>
        Halt
      </button>
      {open && (
        <div className="halt-panel" id="halt-panel" role="group" aria-label="Halt new entries">
          <p>
            Stops new entries at once and cancels the entries still working. Stops and targets stay at the broker. No PIN
            needed; resuming takes your PIN.
          </p>
          {all ? (
            <p className="quiet">Every environment is halted already.</p>
          ) : (
            <>
              <label>
                Why (optional)
                <input value={reason} maxLength={400} onChange={(e) => setReason(e.target.value)} />
              </label>
              <div className="actions">
                {!here && (
                  <button type="button" className="danger" disabled={halt.isPending} onClick={() => halt.mutate(env)}>
                    Halt {ENV_NAME[env]}
                  </button>
                )}
                <button type="button" className="danger" disabled={halt.isPending} onClick={() => halt.mutate('all')}>
                  Halt every environment
                </button>
              </div>
            </>
          )}
          <div className="actions">
            <button type="button" onClick={close}>
              Cancel
            </button>
          </div>
          {halt.isError && <ProblemNote error={halt.error} />}
        </div>
      )}
    </div>
  )
}

export function HaltBanner({ env }: { env: Env }) {
  const api = useApi()
  const saved = useSaved()
  const halts = useHalts()
  const [resuming, setResuming] = useState(false)
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const h = haltOn(halts.data, env)
  const resume = useMutation({
    mutationFn: (v: { scope: HaltScope; pin: string }) => api.post<HaltsView>('/api/v1/halts/resume', v),
    onSuccess: (view) => {
      saved(view)
      setResuming(false)
      setPin('')
      setError(null)
    },
    onError: (e) => {
      const p = pinRefusal(e)
      if (p !== null) {
        if (p.clear) setPin('')
        setTimeout(() => pinBox.current?.focus(), 0)
      }
      setError(p?.text ?? describeError(e))
    },
  })
  if (h === null || halts.data === undefined) return null
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (pin === '' || resume.isPending) return
    resume.mutate({ scope: h.scope, pin })
  }
  const what = h.scope === 'all' ? 'Every environment is halted' : `${ENV_NAME[env]} is halted`
  return (
    <div className="halt-banner" role="status" data-testid="halt-banner">
      <p>
        <strong>{what}</strong> {ACTOR_TEXT[h.actor]} since {when(h.sinceUtc)}: no new entries. Stops and targets stay at the
        broker.
        {!PLAIN_REASONS.includes(h.reason) && h.reason !== '' && <span className="halt-reason"> “{h.reason}”</span>}
      </p>
      {!halts.data.saved && (
        <p className="halt-unsaved">The database isn't answering, so the halt is saved once it does. It applies already.</p>
      )}
      {resuming ? (
        <form className="halt-resume" aria-label={`Resume ${SCOPE_TEXT[h.scope]}`} onSubmit={submit} noValidate>
          <label className="pin">
            Your PIN
            <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
          </label>
          <button type="submit" disabled={pin === '' || resume.isPending}>
            {resume.isPending ? 'Resuming…' : `Resume ${SCOPE_TEXT[h.scope]}`}
          </button>
          <button
            type="button"
            onClick={() => {
              setResuming(false)
              setPin('')
              setError(null)
            }}
          >
            Cancel
          </button>
        </form>
      ) : (
        <button type="button" onClick={() => setResuming(true)}>
          Resume with your PIN
        </button>
      )}
      {error !== null && (
        <p className="problem" role="alert">
          {error}
        </p>
      )}
    </div>
  )
}
