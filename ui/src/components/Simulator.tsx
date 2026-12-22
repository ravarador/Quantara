// Settings → Simulator (Doc 9, 9.10): the fill model's four settings and the regulatory fee rates that Virtual's
// fills, and the predictions Paper and Live compare with IBKR in the calibration report, are made with; and the IBKR
// price plan that Virtual's commissions and every environment's check on costs count on. Until you save any it runs
// on its built-in defaults, version sim-2. A change takes the PIN and starts a new version, so the promotion check's
// count of Virtual sessions starts again; during a session that has booked orders it waits for the next open.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { PricePlan, SimulatorRequest, SimulatorView } from '../api/types.gen'
import { isProblem } from '../api/client'
import { useApi } from '../api/hooks'
import { pinRefusal } from '../pin'
import { describeError, ProblemNote } from './Problem'

export const SIMULATOR_POLL_MS = 30_000
const KEY = ['simulator'] as const

export type SimKey = 'arrivalMs' | 'stopMs' | 'impactTicks' | 'queueFraction' | 'secRate' | 'tafPerShare' | 'tafMax' | 'catPerShare'
export type SimDraft = Record<SimKey, string> & { plan: PricePlan }

export const PLANS: Record<PricePlan, string> = { TIERED: 'Tiered', FIXED: 'Fixed' }

type Kind = { whole: true; max: number } | { whole: false; max: number; optional?: boolean }
export const FIELDS: { key: SimKey; label: string; note: string; kind: Kind }[] = [
  {
    key: 'arrivalMs',
    label: 'Order arrival (ms)',
    note: 'From sending an order, a change or a cancel to it taking effect.',
    kind: { whole: true, max: 10_000 },
  },
  {
    key: 'stopMs',
    label: 'Stop to market (ms)',
    note: 'From a stop’s trigger to its market order taking effect.',
    kind: { whole: true, max: 10_000 },
  },
  {
    key: 'impactTicks',
    label: 'Price impact (ticks)',
    note: 'How many cents worse each further displayed size costs an order that crosses the spread.',
    kind: { whole: true, max: 20 },
  },
  {
    key: 'queueFraction',
    label: 'Queue ahead (0 to 1)',
    note: 'The share of the displayed size at your price assumed to be ahead of you when you join it.',
    kind: { whole: false, max: 1 },
  },
  { key: 'secRate', label: 'SEC fee rate', note: 'Times the value of each sale.', kind: { whole: false, max: 0.001 } },
  {
    key: 'tafPerShare',
    label: 'FINRA TAF (USD a share sold)',
    note: 'On a fee holiday until 31 December 2026.',
    kind: { whole: false, max: 0.01 },
  },
  { key: 'tafMax', label: 'FINRA TAF cap (USD a trade)', note: 'Empty: no cap.', kind: { whole: false, max: 100, optional: true } },
  { key: 'catPerShare', label: 'FINRA CAT fee (USD a share)', note: 'On every share bought or sold.', kind: { whole: false, max: 0.01 } },
]

/** The built-in defaults, version sim-2. */
export const DEFAULTS: SimDraft = {
  arrivalMs: '300',
  stopMs: '250',
  impactTicks: '1',
  queueFraction: '1',
  secRate: '0.0000206',
  tafPerShare: '0',
  tafMax: '',
  catPerShare: '0.000003',
  plan: 'TIERED',
}

export function draftOf(v: SimulatorView): SimDraft {
  return {
    arrivalMs: String(v.arrivalMs),
    stopMs: String(v.stopMs),
    impactTicks: String(v.impactTicks),
    queueFraction: v.queueFraction,
    secRate: v.secRate,
    tafPerShare: v.tafPerShare,
    tafMax: v.tafMax ?? '',
    catPerShare: v.catPerShare,
    plan: v.plan,
  }
}

/** What is wrong with each setting you typed, if anything. */
export function problems(d: SimDraft): Partial<Record<SimKey, string>> {
  const out: Partial<Record<SimKey, string>> = {}
  for (const f of FIELDS) {
    const t = d[f.key].trim()
    if (t === '' && f.kind.whole === false && f.kind.optional === true) continue
    const ok = f.kind.whole ? /^\d+$/.test(t) : /^\d+(\.\d+)?$/.test(t)
    if (!ok) {
      out[f.key] = f.kind.whole ? 'Enter a whole number.' : 'Enter a number, such as 0.5.'
    } else if (Number(t) > f.kind.max) {
      out[f.key] = `At most ${f.kind.max}.`
    }
  }
  return out
}

function request(d: SimDraft, pin: string): SimulatorRequest {
  return {
    arrivalMs: Number(d.arrivalMs.trim()),
    stopMs: Number(d.stopMs.trim()),
    impactTicks: Number(d.impactTicks.trim()),
    queueFraction: d.queueFraction.trim(),
    secRate: d.secRate.trim(),
    tafPerShare: d.tafPerShare.trim(),
    tafMax: d.tafMax.trim() === '' ? null : d.tafMax.trim(),
    catPerShare: d.catPerShare.trim(),
    plan: d.plan,
    pin,
  }
}

function shown(v: SimulatorView, key: SimKey): string {
  const d = draftOf(v)[key]
  return key === 'tafMax' && d === '' ? 'No cap' : d
}

export function Simulator() {
  const api = useApi()
  const qc = useQueryClient()
  const q = useQuery({
    queryKey: KEY,
    queryFn: () => api.get<SimulatorView>('/api/v1/simulator'),
    refetchInterval: SIMULATOR_POLL_MS,
  })
  const [draft, setDraft] = useState<SimDraft | null>(null)
  const [pin, setPin] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [refused, setRefused] = useState<string[]>([])
  const [message, setMessage] = useState<string | null>(null)
  const pinBox = useRef<HTMLInputElement>(null)
  const save = useMutation({
    mutationFn: (body: SimulatorRequest) => api.put<SimulatorView>('/api/v1/simulator', body),
    onSuccess: (view) => {
      const was = q.data?.version
      qc.setQueryData(KEY, view)
      setDraft(null)
      setPin('')
      setError(null)
      setRefused([])
      setMessage(
        view.version === was
          ? `Saved. Nothing changed: the simulator stays on ${view.version}.`
          : `Saved as version ${view.version}. Virtual uses it now, or from the next open if it has orders booked in a session open now.`,
      )
    },
    onError: (e) => {
      setMessage(null)
      const p = pinRefusal(e)
      if (p !== null) {
        if (p.clear) setPin('')
        setTimeout(() => pinBox.current?.focus(), 0)
        setError(p.text)
        return
      }
      if (isProblem(e, 'VALIDATION')) setRefused(e.problem.fields ?? [])
      setError(describeError(e))
    },
  })
  const bad = draft === null ? {} : problems(draft)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (draft === null || save.isPending) return
    if (Object.keys(bad).length > 0) {
      setMessage(null)
      setError('Fix the settings marked below first.')
      return
    }
    if (pin === '') {
      setMessage(null)
      setError('Enter your PIN to change the simulator.')
      setTimeout(() => pinBox.current?.focus(), 0)
      return
    }
    save.mutate(request(draft, pin))
  }
  const edit = (key: SimKey, v: string) => {
    setDraft((d) => (d === null ? d : { ...d, [key]: v }))
    setRefused((r) => r.filter((k) => k !== key))
    setMessage(null)
  }

  let body
  if (q.isPending) body = <p className="quiet">Loading…</p>
  else if (q.isError) body = <ProblemNote error={q.error} />
  else
    body = (
      <>
        <p data-testid="simulator-version">
          Version {q.data.version}: {q.data.isDefault ? 'the built-in defaults.' : 'settings you saved.'}
        </p>
        {draft === null ? (
          <>
            <table className="grid simulator">
              <tbody>
                <tr data-testid="sim-plan">
                  <th scope="row">IBKR price plan</th>
                  <td className="number">{PLANS[q.data.plan]}</td>
                </tr>
                {FIELDS.map((f) => (
                  <tr key={f.key} data-testid={`sim-${f.key}`}>
                    <th scope="row">{f.label}</th>
                    <td className="number">{shown(q.data, f.key)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            <button
              type="button"
              onClick={() => {
                setDraft(draftOf(q.data))
                setMessage(null)
                setError(null)
              }}
            >
              Change the settings
            </button>
          </>
        ) : (
          <form aria-label="Simulator settings" onSubmit={submit} noValidate>
            <p>
              <button type="button" onClick={() => setDraft({ ...draft, impactTicks: '0', queueFraction: '0' })}>
                Fill from the top of the book
              </button>{' '}
              <button type="button" onClick={() => setDraft({ ...DEFAULTS })}>
                Built-in defaults
              </button>
            </p>
            <p className="quiet">
              Top of the book is how IBKR documents its paper fills: no price impact and nobody ahead of you. It changes only those two.
            </p>
            <table className="grid simulator">
              <tbody>
                <tr>
                  <th scope="row">
                    <label htmlFor="sim-plan-input">IBKR price plan</label>
                    <div className="quiet note">
                      What an order costs in Virtual, and what the check on costs expects in every environment, so pick the one your IBKR
                      account is on. Tiered is USD 0.0035 a share and at least USD 0.35 an order, plus exchange and clearing fees. Fixed is USD
                      0.005 a share and at least USD 1.00.
                    </div>
                  </th>
                  <td>
                    <select
                      id="sim-plan-input"
                      value={draft.plan}
                      onChange={(e) => {
                        const plan = e.target.value === 'FIXED' ? 'FIXED' : 'TIERED'
                        setDraft((d) => (d === null ? d : { ...d, plan }))
                        setMessage(null)
                      }}
                    >
                      {(['TIERED', 'FIXED'] as const).map((p) => (
                        <option key={p} value={p}>
                          {PLANS[p]}
                        </option>
                      ))}
                    </select>
                  </td>
                </tr>
                {FIELDS.map((f) => {
                  const id = `sim-${f.key}-input`
                  const problem = bad[f.key] ?? (refused.includes(f.key) ? 'The service refused this value.' : null)
                  return (
                    <tr key={f.key}>
                      <th scope="row">
                        <label htmlFor={id}>{f.label}</label>
                        <div className="quiet note">{f.note}</div>
                      </th>
                      <td>
                        <input
                          id={id}
                          className="value"
                          inputMode={f.kind.whole ? 'numeric' : 'decimal'}
                          autoComplete="off"
                          value={draft[f.key]}
                          aria-invalid={problem !== null}
                          onChange={(e) => edit(f.key, e.target.value)}
                        />
                        {problem !== null && <div className="problem field-problem">{problem}</div>}
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
            <p className="warn" data-testid="simulator-warning">
              New settings are a new simulator version. The promotion check counts only Virtual sessions on the newest version, so its count
              of 10 starts again once Virtual fills on it. Saving the built-in defaults again goes back to sim-2.
            </p>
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
              {save.isPending ? 'Saving…' : 'Save'}
            </button>
            <button
              type="button"
              onClick={() => {
                setDraft(null)
                setPin('')
                setError(null)
                setRefused([])
              }}
            >
              Cancel
            </button>
          </form>
        )}
      </>
    )
  return (
    <section className="simulator" aria-label="Simulator">
      <h2>Simulator</h2>
      <p className="quiet">
        Virtual’s fills are made with these settings, and so are the predictions Paper and Live compare with IBKR’s fills in the calibration
        report. A change applies at once outside a session; during one that has booked orders, it waits for the next open, so a session’s
        fills are all of one version.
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
