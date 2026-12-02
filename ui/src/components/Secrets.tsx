// Settings → Secrets (Doc 10, 10.3): the Telegram bot token, the healthchecks.io ping URL, the Anthropic API key and
// the Alpha Vantage API key.
// They are stored on the PC, encrypted for its account with Windows DPAPI, and never come back: the page knows only
// whether each is stored and when. Storing, replacing and removing each take the PIN and write an audit row with the
// name only.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { SecretsView, SecretView } from '../api/types.gen'
import { ApiError, isProblem } from '../api/client'
import { useApi } from '../api/hooks'
import { ALERTS } from '../alerts'
import { when } from '../format'
import { describeError, ProblemNote } from './Problem'

export const SECRETS = ['secrets'] as const

/** What stops working once a secret is removed. */
const WITHOUT: Record<string, string> = {
  telegram_bot_token: 'Alerts stay on the dashboard, and /status and /halt stop answering.',
  healthchecks_ping_url: 'The heartbeat stops, so nothing emails you if the service goes quiet.',
  anthropic_api_key: 'The AI stays off.',
  alphavantage_api_key: 'No new earnings dates are fetched each morning.',
}

export function Secrets() {
  const api = useApi()
  const q = useQuery({ queryKey: SECRETS, queryFn: () => api.get<SecretsView>('/api/v1/secrets') })
  return (
    <div className="secrets" data-testid="secrets">
      <h2>Secrets</h2>
      <p className="quiet">
        Shared by all three environments. Each is kept on this PC, encrypted with Windows DPAPI, and never shown again
        once stored: you can only replace or remove it. Every change takes your PIN, and the audit log records its name,
        never its value.
      </p>
      {q.isPending ? (
        <p className="quiet">Loading…</p>
      ) : q.isError ? (
        <ProblemNote error={q.error} />
      ) : (
        <>
          {!q.data.available && (
            <p className="problem" role="note">
              This service has no secrets file, so nothing can be stored.
            </p>
          )}
          <ul className="secret-list">
            {q.data.secrets.map((s) => (
              <SecretItem key={s.name} secret={s} available={q.data.available} />
            ))}
          </ul>
        </>
      )}
    </div>
  )
}

/** The ISO time in a PIN_LOCKED refusal's detail ("Locked until 2026-11-30T15:15:00Z"). */
function lockedUntil(e: ApiError): string | null {
  return /(\d{4}-\d\d-\d\dT[\d:.]+Z)/.exec(e.problem.detail ?? '')?.[1] ?? null
}

type Mode = 'store' | 'remove' | null
type Change = { mode: 'store'; value: string; pin: string } | { mode: 'remove'; pin: string }

function SecretItem({ secret: s, available }: { secret: SecretView; available: boolean }) {
  const api = useApi()
  const qc = useQueryClient()
  const [mode, setMode] = useState<Mode>(null)
  const [value, setValue] = useState('')
  const [pin, setPin] = useState('')
  const [valueProblem, setValueProblem] = useState<string | null>(null)
  const [message, setMessage] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const stored = s.setUtc !== null
  const id = `secret-${s.name}`

  const close = () => {
    setMode(null)
    setValue('')
    setPin('')
    setValueProblem(null)
    setError(null)
  }
  const open = (m: Mode) => {
    close()
    setMessage(null)
    setMode(m)
  }

  const change = useMutation({
    mutationFn: (c: Change) =>
      c.mode === 'store'
        ? api.put<SecretsView>(`/api/v1/secrets/${s.name}`, { value: c.value, pin: c.pin })
        : api.del<SecretsView>(`/api/v1/secrets/${s.name}`, { pin: c.pin }),
    onSuccess: (view, c) => {
      qc.setQueryData(SECRETS, view)
      // The change raised a security alert.
      void qc.invalidateQueries({ queryKey: ALERTS })
      close()
      setMessage(c.mode === 'store' ? `Stored. The ${s.label} is never shown again; you can replace or remove it.` : `Removed the ${s.label}.`)
    },
    onError: (e, c) => {
      setMessage(null)
      if (isProblem(e, 'PIN_INVALID')) {
        setPin('')
        setError('Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.')
        setTimeout(() => pinBox.current?.focus(), 0)
      } else if (isProblem(e, 'PIN_LOCKED')) {
        const until = lockedUntil(e)
        setPin('')
        setError(`PIN actions are locked${until === null ? '' : ` until ${when(until)}`} after 5 wrong PINs.`)
      } else if (isProblem(e, 'PIN_REQUIRED')) {
        setError('This takes your PIN.')
        setTimeout(() => pinBox.current?.focus(), 0)
      } else if (isProblem(e, 'VALIDATION') && (e.problem.fields ?? []).includes('value')) {
        setValueProblem(e.problem.detail ?? e.problem.title)
        setError(null)
      } else if (isProblem(e, 'NOT_FOUND') && c.mode === 'remove') {
        close()
        setError(`The ${s.label} was already removed.`)
        void qc.invalidateQueries({ queryKey: SECRETS })
      } else {
        setError(describeError(e))
      }
    },
  })

  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (mode === null || change.isPending || pin === '' || (mode === 'store' && value.trim() === '')) return
    change.mutate(mode === 'store' ? { mode, value, pin } : { mode, pin })
  }

  const pinField = (
    <label className="pin">
      Your PIN
      <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
    </label>
  )

  return (
    <li className="secret" data-testid={id}>
      <div className="secret-head">
        <strong>{s.label}</strong>
        <span className={`state ${!stored ? 'state-missing' : s.readable === false ? 'state-down' : 'state-healthy'}`}>
          {stored ? `Stored ${when(s.setUtc!)}` : 'Not stored'}
        </span>
      </div>
      <p className="quiet secret-purpose">{s.purpose}</p>
      {s.readable === true && <p className="quiet secret-readable">The service can read it.</p>}
      {s.readable === false && (
        <p className="problem secret-readable" role="alert">
          The service can't read it: Windows won't decrypt it under the service's account. Replace it to store it again.
        </p>
      )}
      {mode === null && available && (
        <div className="actions">
          <button type="button" onClick={() => open('store')}>
            {stored ? 'Replace' : 'Store'}
          </button>
          {stored && (
            <button type="button" onClick={() => open('remove')}>
              Remove
            </button>
          )}
        </div>
      )}
      {mode === 'store' && (
        <form aria-label={`${stored ? 'Replace' : 'Store'} the ${s.label}`} onSubmit={submit} noValidate>
          <label>
            {stored ? `The new ${s.label}` : `The ${s.label}`}
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              autoCapitalize="off"
              value={value}
              aria-invalid={valueProblem !== null}
              aria-describedby={valueProblem !== null ? `${id}-problem` : undefined}
              onChange={(e) => {
                setValue(e.target.value)
                setValueProblem(null)
              }}
            />
            {valueProblem !== null && (
              <span className="problem field-problem" id={`${id}-problem`}>
                {valueProblem}
              </span>
            )}
          </label>
          {pinField}
          <div className="actions">
            <button type="submit" disabled={value.trim() === '' || pin === '' || change.isPending}>
              {change.isPending ? 'Storing…' : stored ? 'Replace it' : 'Store it'}
            </button>
            <button type="button" onClick={close}>
              Cancel
            </button>
          </div>
        </form>
      )}
      {mode === 'remove' && (
        <form className="confirm" aria-label={`Remove the ${s.label}`} onSubmit={submit} noValidate>
          <p>
            <strong>Remove the {s.label}?</strong> {WITHOUT[s.name] ?? ''}
          </p>
          {pinField}
          <button type="submit" className="danger" disabled={pin === '' || change.isPending}>
            {change.isPending ? 'Removing…' : 'Yes, remove it'}
          </button>
          <button type="button" onClick={close}>
            Go back
          </button>
        </form>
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
    </li>
  )
}
