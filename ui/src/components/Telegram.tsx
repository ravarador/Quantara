// Settings → Telegram (NOT-1; Doc 10, 10.9): which chat your alerts go to, and connecting one. Connecting takes the
// PIN and shows a code for 10 minutes; you send it to your bot from your phone (the link does it in one tap), and the
// chat that sends it becomes the only one whose /status and /halt count. Disconnecting takes the PIN too.
import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { TelegramView } from '../api/types.gen'
import { isProblem } from '../api/client'
import { useApi } from '../api/hooks'
import { ALERTS } from '../alerts'
import { when } from '../format'
import { pinRefusal } from '../pin'
import { describeError, ProblemNote } from './Problem'

export const TELEGRAM = ['telegram'] as const
/** How often the card asks while a code waits for its message, and otherwise. */
export const PAIRING_POLL_MS = 2_000
export const TELEGRAM_POLL_MS = 15_000

type Mode = 'connect' | 'disconnect' | null

export function Telegram() {
  const api = useApi()
  const qc = useQueryClient()
  const q = useQuery({
    queryKey: TELEGRAM,
    queryFn: () => api.get<TelegramView>('/api/v1/telegram'),
    refetchInterval: (query) => (query.state.data?.pairing ? PAIRING_POLL_MS : TELEGRAM_POLL_MS),
  })
  const [mode, setMode] = useState<Mode>(null)
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [message, setMessage] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const close = () => {
    setMode(null)
    setPin('')
    setError(null)
  }
  const start = (m: Mode) => {
    close()
    setMessage(null)
    setMode(m)
  }
  // The chat that sent the code: say so once, and the security alert it raised shows in the header.
  const lastChat = useRef<string | null | undefined>(undefined)
  const chatName = q.data === undefined ? undefined : (q.data.chat?.name ?? null)
  useEffect(() => {
    if (chatName === undefined) return
    if (lastChat.current === null && chatName !== null) {
      setMessage(`Connected to ${chatName}. Alerts come to that chat now.`)
      void qc.invalidateQueries({ queryKey: ALERTS })
    }
    lastChat.current = chatName
  }, [chatName, qc])
  const refused = (e: unknown) => {
    const p = pinRefusal(e)
    if (p !== null) {
      if (p.clear) setPin('')
      setTimeout(() => pinBox.current?.focus(), 0)
    }
    setError(p?.text ?? describeError(e))
  }
  const change = useMutation({
    mutationFn: (v: { mode: 'connect' | 'disconnect'; pin: string }) =>
      v.mode === 'connect'
        ? api.post<TelegramView>('/api/v1/telegram/connect', { pin: v.pin })
        : api.del<TelegramView>('/api/v1/telegram', { pin: v.pin }),
    onSuccess: (view, v) => {
      qc.setQueryData(TELEGRAM, view)
      close()
      if (v.mode === 'disconnect') {
        void qc.invalidateQueries({ queryKey: ALERTS })
        setMessage('Disconnected. Alerts stay on the dashboard, and /status and /halt stop answering.')
      } else {
        setMessage(null)
      }
    },
    onError: (e, v) => {
      setMessage(null)
      if (v.mode === 'disconnect' && isProblem(e, 'NOT_FOUND')) {
        close()
        void qc.invalidateQueries({ queryKey: TELEGRAM })
        setError('No chat was connected.')
      } else {
        refused(e)
      }
    },
  })
  const test = useMutation({
    mutationFn: () => api.post<TelegramView>('/api/v1/telegram/test'),
    onSuccess: () => {
      setError(null)
      setMessage('Sent. It should be in your chat now.')
    },
    onError: (e) => {
      setMessage(null)
      setError(describeError(e))
    },
  })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (mode === null || pin === '' || change.isPending) return
    change.mutate({ mode, pin })
  }

  const pinField = (
    <label className="pin">
      Your PIN
      <input ref={pinBox} type="password" inputMode="numeric" autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} />
    </label>
  )

  let body
  if (q.isPending) body = <p className="quiet">Loading…</p>
  else if (q.isError) body = <ProblemNote error={q.error} />
  else {
    const t = q.data
    body = (
      <>
        <p data-testid="telegram-state">
          {!t.tokenStored
            ? 'Store the Telegram bot token in Secrets below first. BotFather gives it to you when you make the bot.'
            : t.chat !== null
              ? `Alerts go to ${t.chat.name}, connected ${when(t.chat.connectedUtc)}. /status and /halt work from that chat only.`
              : t.bot === null
                ? 'Checking the token with Telegram…'
                : `No chat connected to ${t.bot} yet, so alerts stay on the dashboard.`}
        </p>
        {t.problem !== null && (
          <p className="problem" role="alert" data-testid="telegram-problem">
            {t.problem}
          </p>
        )}
        {t.pairing !== null && t.chat === null && (
          <div className="pairing" data-testid="telegram-pairing">
            <p>
              On your phone, open{' '}
              <a href={t.pairing.link} target="_blank" rel="noopener noreferrer">
                {t.pairing.link}
              </a>{' '}
              and press Start, or send <code>/start {t.pairing.code}</code> to {t.bot}. The code works once, until{' '}
              {when(t.pairing.expiresUtc)}.
            </p>
            <p className="code" aria-label="The code">
              {t.pairing.code}
            </p>
            <p className="quiet">Waiting for your message…</p>
          </div>
        )}
        {mode === null && t.tokenStored && (
          <div className="actions">
            <button type="button" disabled={t.bot === null} onClick={() => start('connect')}>
              {t.chat === null ? (t.pairing === null ? 'Connect your chat' : 'New code') : 'Connect another chat'}
            </button>
            {t.chat !== null && (
              <>
                <button type="button" disabled={test.isPending} onClick={() => test.mutate()}>
                  {test.isPending ? 'Sending…' : 'Send a test'}
                </button>
                <button type="button" onClick={() => start('disconnect')}>
                  Disconnect
                </button>
              </>
            )}
          </div>
        )}
        {mode === 'connect' && (
          <form aria-label="Connect a Telegram chat" onSubmit={submit} noValidate>
            <p className="quiet">
              Your PIN, then a code to send the bot from your phone within 10 minutes.
              {t.chat !== null && ` The chat that sends it replaces ${t.chat.name}.`}
            </p>
            {pinField}
            <div className="actions">
              <button type="submit" disabled={pin === '' || change.isPending}>
                {change.isPending ? 'Asking…' : 'Show the code'}
              </button>
              <button type="button" onClick={close}>
                Cancel
              </button>
            </div>
          </form>
        )}
        {mode === 'disconnect' && t.chat !== null && (
          <form className="confirm" aria-label="Disconnect Telegram" onSubmit={submit} noValidate>
            <p>
              <strong>Disconnect {t.chat.name}?</strong> Alerts stay on the dashboard, and /status and /halt stop answering.
            </p>
            {pinField}
            <button type="submit" className="danger" disabled={pin === '' || change.isPending}>
              {change.isPending ? 'Disconnecting…' : 'Yes, disconnect'}
            </button>
            <button type="button" onClick={close}>
              Go back
            </button>
          </form>
        )}
      </>
    )
  }
  return (
    <div className="telegram" data-testid="telegram">
      <h2>Telegram</h2>
      <p className="quiet">
        One chat for all three environments: your alerts come there, and /status and /halt work from it on your phone.
        /halt only stops entries; you resume on the dashboard, with your PIN.
      </p>
      {body}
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
    </div>
  )
}
