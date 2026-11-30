// Live's arming on every Live page (ENV-5; Doc 4, 4.3; criterion 9): while disarmed, Live can't open a position, and
// the page says so and offers to arm it with ARM LIVE typed out and your PIN; while armed it says until when, and
// Disarm stops new entries at once, with no PIN. Stops and exits work either way. A restart of the service, or
// 5:00 PM in New York, disarms it.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { ArmingView } from '../api/types.gen'
import { useApi } from '../api/hooks'
import { ARMING, CONFIRM, useArming } from '../arming'
import { when } from '../format'
import { pinRefusal } from '../pin'
import { describeError } from './Problem'

function useSaved() {
  const qc = useQueryClient()
  return (view: ArmingView) => {
    qc.setQueryData(ARMING, view)
    // The health page's Live entries gate says whether Live is armed.
    void qc.invalidateQueries({ queryKey: ['status'] })
  }
}

export function ArmingBanner() {
  const api = useApi()
  const saved = useSaved()
  const arming = useArming()
  const [open, setOpen] = useState(false)
  const [typed, setTyped] = useState('')
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const close = () => {
    setOpen(false)
    setTyped('')
    setPin('')
    setError(null)
  }
  const arm = useMutation({
    mutationFn: (v: { confirm: string; pin: string }) => api.post<ArmingView>('/api/v1/env/live/arm', v),
    onSuccess: (view) => {
      saved(view)
      close()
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
  const disarm = useMutation({
    mutationFn: () => api.post<ArmingView>('/api/v1/env/live/disarm'),
    onSuccess: saved,
  })
  const a = arming.data
  if (a === undefined) {
    return arming.isError ? (
      <div className="arming arming-unknown" role="region" aria-label="Live arming" aria-live="polite" data-testid="arming">
        <p>
          <strong>Live's arming can't be read.</strong> Until it can, take Live as disarmed: no new entries.
        </p>
      </div>
    ) : null
  }
  const ready = typed === CONFIRM && pin !== '' && !arm.isPending
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (!ready) return
    arm.mutate({ confirm: typed, pin })
  }
  if (a.armed && a.untilUtc !== null) {
    return (
      <div className="arming arming-on" role="region" aria-label="Live arming" aria-live="polite" data-testid="arming">
        <p>
          <strong>Live is armed</strong> until 5:00 PM in New York ({when(a.untilUtc)} here), or
          until the service restarts. It may open positions.
          {a.by !== null && a.sinceUtc !== null && (
            <span className="quiet"> Armed by {a.by} at {when(a.sinceUtc)}.</span>
          )}
        </p>
        <button type="button" className="danger" disabled={disarm.isPending} onClick={() => disarm.mutate()}>
          {disarm.isPending ? 'Disarming…' : 'Disarm Live'}
        </button>
        {disarm.isError && (
          <p className="problem" role="alert">
            {describeError(disarm.error)}
          </p>
        )}
      </div>
    )
  }
  return (
    <div className="arming arming-off" role="region" aria-label="Live arming" aria-live="polite" data-testid="arming">
      <p>
        <strong>Live is disarmed:</strong> it can't open positions. Stops and exits still work. Arming lasts until 5:00 PM in
        New York or until the service restarts.
      </p>
      {!a.saved && <p className="halt-unsaved">The database isn't answering, so the disarm is saved once it does. It applies already.</p>}
      {open ? (
        <form className="arming-form" aria-label="Arm Live" onSubmit={submit} noValidate>
          <label>
            Type {CONFIRM}
            <input
              value={typed}
              autoComplete="off"
              autoCapitalize="characters"
              spellCheck={false}
              aria-describedby="arming-hint"
              onChange={(e) => setTyped(e.target.value)}
            />
          </label>
          <label className="pin">
            Your PIN
            <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
          </label>
          <p id="arming-hint" className="quiet">
            {typed === '' || typed === CONFIRM ? 'Live trades real money at IBKR.' : `Type ${CONFIRM} exactly, in capitals.`}
          </p>
          <div className="actions">
            <button type="submit" className="danger" disabled={!ready}>
              {arm.isPending ? 'Arming…' : 'Arm Live'}
            </button>
            <button type="button" onClick={close}>
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <button type="button" className="danger" onClick={() => setOpen(true)}>
          Arm Live…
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
