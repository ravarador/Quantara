// The scanner screen (Stage 5, B52): the morning's list for your approval (UNI-4), with the day's universe against
// its cap (UNI-5); the scanner's filters; the earnings dates the bots trade around (Doc 8, 8.11), where yours replace
// the feed's; and splits and dividends entered by hand (Doc 9, 9.7). A suggestion is only a suggestion: nothing is
// watched or traded until you approve it.
import { useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type {
  ActionKind,
  CorporateAction,
  EarningsList,
  EarningsTiming,
  Env,
  NewCorporateAction,
  ScannerSettings,
  Scope,
  StockSearch,
  Suggestion,
  SuggestionsView,
} from '../api/types.gen'
import { ApiError } from '../api/client'
import { useApi } from '../api/hooks'
import { ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { useEnv, usePageTitle } from '../page'
import { listing } from '../stocks'

export const TIMING_LABEL: Record<EarningsTiming, string> = {
  BMO: 'Before the open',
  AMC: 'After the close',
  UNKNOWN: 'Time not known',
}

const STATUS_LABEL: Record<string, string> = {
  PENDING: 'Waiting for you',
  APPROVED_DAY: 'Approved for the day',
  APPROVED_STANDING: 'Approved, standing',
  REJECTED: 'Rejected',
  EXPIRED: 'Expired',
}

function refusedFields(e: unknown): string[] {
  return e instanceof ApiError ? (e.problem.fields ?? []) : []
}

export function Scanner() {
  const env = useEnv()
  usePageTitle(env, 'Scanner')
  return (
    <section className="scanner">
      <h1>{ENV_NAME[env]} scanner</h1>
      <p className="quiet">
        Each trading morning at 8:30 the scanner suggests stocks for {ENV_NAME[env]}’s bots. Nothing is watched or traded until you
        approve it here.
      </p>
      <Suggestions env={env} />
      <Earnings />
      <Actions />
      <Filters env={env} />
    </section>
  )
}

function Suggestions({ env }: { env: Env }) {
  const api = useApi()
  const [day, setDay] = useState('')
  const list = useQuery({
    queryKey: ['suggestions', env, day],
    queryFn: () => api.get<SuggestionsView>(`/api/v1/env/${env}/scanner/suggestions${day === '' ? '' : `?date=${day}`}`),
    placeholderData: (previous) => previous,
  })
  return (
    <>
      <h2>The morning’s list</h2>
      <form className="inline" onSubmit={(e) => e.preventDefault()}>
        <label>
          Day (New York)
          <input type="date" value={day === '' ? (list.data?.today ?? '') : day} onChange={(e) => setDay(e.target.value)} />
        </label>
      </form>
      {list.isPending ? (
        <p className="quiet">Loading the list…</p>
      ) : list.isError ? (
        <ProblemNote error={list.error} />
      ) : (
        <>
          <p data-testid="universe">
            {list.data.universeCount} of {list.data.universeCap} stocks are watched on {list.data.date}, across the three
            environments.
          </p>
          {list.data.suggestions.length === 0 ? (
            <p>No suggestions for {list.data.date}.</p>
          ) : (
            <div className={list.isPlaceholderData ? 'scroll refreshing' : 'scroll'}>
              <table className="grid">
                <thead>
                  <tr>
                    <th scope="col">Stock</th>
                    <th scope="col">Bot</th>
                    <th scope="col">Why</th>
                    <th scope="col">Status</th>
                    <th scope="col">
                      <span className="visually-hidden">Decision</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {list.data.suggestions.map((s) => (
                    <Row key={s.suggestionId} env={env} s={s} past={s.tradingDate < list.data.today} />
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
    </>
  )
}

function Row({ env, s, past }: { env: Env; s: Suggestion; past: boolean }) {
  const api = useApi()
  const qc = useQueryClient()
  const [monitor, setMonitor] = useState(true)
  const [trade, setTrade] = useState(true)
  const done = () => {
    void qc.invalidateQueries({ queryKey: ['suggestions', env] })
    void qc.invalidateQueries({ queryKey: ['universe', env] })
  }
  const approve = useMutation({
    mutationFn: (scope: Scope) =>
      api.post(`/api/v1/env/${env}/scanner/suggestions/${s.suggestionId}/approve`, { scope, canMonitor: monitor, canTrade: monitor && trade }),
    onSuccess: done,
  })
  const reject = useMutation({
    mutationFn: () => api.post(`/api/v1/env/${env}/scanner/suggestions/${s.suggestionId}/reject`),
    onSuccess: done,
  })
  const busy = approve.isPending || reject.isPending
  const error = approve.error ?? reject.error
  return (
    <tr data-testid="suggestion">
      <th scope="row">
        {s.stock.symbol} <span className="quiet">{listing(s.stock)}</span>
      </th>
      <td>{s.botName}</td>
      <td>
        #{s.rank} · {s.reason}
      </td>
      <td>{STATUS_LABEL[s.status] ?? s.status}</td>
      <td>
        {s.status === 'PENDING' && !past ? (
          <div className="actions">
            <label>
              <input
                type="checkbox"
                checked={monitor}
                onChange={(e) => {
                  setMonitor(e.target.checked)
                  if (!e.target.checked) setTrade(false)
                }}
              />{' '}
              Monitor
            </label>
            <label>
              <input type="checkbox" checked={monitor && trade} disabled={!monitor} onChange={(e) => setTrade(e.target.checked)} /> Trade
            </label>
            <button type="button" disabled={busy} onClick={() => approve.mutate('day')}>
              Approve for {s.tradingDate}
            </button>
            <button type="button" disabled={busy} onClick={() => approve.mutate('standing')}>
              Approve standing
            </button>
            <button type="button" disabled={busy} onClick={() => reject.mutate()}>
              Reject
            </button>
            {env === 'live' && monitor && trade && <p className="warn">In Live, Trade lets the bot trade {s.stock.symbol} with real money.</p>}
            {error !== null && <ProblemNote error={error} />}
          </div>
        ) : null}
      </td>
    </tr>
  )
}

/** The one active US-dollar stock with exactly this symbol, from the search. */
async function findStock(api: ReturnType<typeof useApi>, symbol: string) {
  const sym = symbol.trim().toUpperCase()
  const found = await api.get<StockSearch>(`/api/v1/instruments?q=${encodeURIComponent(sym)}`)
  const exact = found.stocks.filter((s) => s.symbol === sym && s.currency === 'USD')
  if (exact.length !== 1) throw new Error(exact.length === 0 ? `No US-dollar stock ${sym} is known. Add it on the Stocks page first.` : `${sym} has more than one US-dollar listing.`)
  return exact[0]!
}

function Note({ error }: { error: unknown }) {
  return error instanceof ApiError ? (
    <ProblemNote error={error} />
  ) : (
    <p className="problem" role="alert">
      {error instanceof Error ? error.message : String(error)}
    </p>
  )
}

function Earnings() {
  const api = useApi()
  const qc = useQueryClient()
  const list = useQuery({ queryKey: ['earnings'], queryFn: () => api.get<EarningsList>('/api/v1/earnings') })
  const [symbol, setSymbol] = useState('')
  const [date, setDate] = useState('')
  const [timing, setTiming] = useState<EarningsTiming>('AMC')
  const enter = useMutation({
    mutationFn: async () => {
      const s = await findStock(api, symbol)
      return api.post('/api/v1/earnings', { instrumentId: s.instrumentId, date, timing })
    },
    onSuccess: () => {
      setSymbol('')
      setDate('')
      void qc.invalidateQueries({ queryKey: ['earnings'] })
    },
  })
  const withdraw = useMutation({
    mutationFn: (d: { instrumentId: string; date: string }) => api.del(`/api/v1/earnings/${d.instrumentId}/${d.date}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['earnings'] }),
  })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    enter.mutate()
  }
  const bad = refusedFields(enter.error)
  return (
    <>
      <h2>Earnings dates</h2>
      <p className="quiet">
        A held stock that reports before the next open is closed at the 3:30 call. Alpha Vantage’s dates come at 8:00 with no time
        of day; a date you enter replaces the feed’s for that quarter.
      </p>
      {list.isPending ? (
        <p className="quiet">Loading the dates…</p>
      ) : list.isError ? (
        <ProblemNote error={list.error} />
      ) : (
        <>
          {list.data.lastFetchFailed && (
            <p className="warn" role="alert">
              The newest earnings fetch failed. The feed’s dates may be out of date: enter the dates of held stocks by hand.
            </p>
          )}
          {list.data.dates.length === 0 ? (
            <p>No earnings dates from {list.data.from} on.</p>
          ) : (
            <table className="grid">
              <thead>
                <tr>
                  <th scope="col">Date</th>
                  <th scope="col">Stock</th>
                  <th scope="col">When</th>
                  <th scope="col">From</th>
                  <th scope="col">
                    <span className="visually-hidden">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {list.data.dates.map((d) => (
                  <tr key={`${d.stock.instrumentId}-${d.date}`} data-testid="earnings">
                    <td>{d.date}</td>
                    <th scope="row">{d.stock.symbol}</th>
                    <td>{TIMING_LABEL[d.timing]}</td>
                    <td>{d.source === 'MANUAL' ? 'You' : 'Alpha Vantage'}</td>
                    <td>
                      {d.source === 'MANUAL' && (
                        <button type="button" disabled={withdraw.isPending} onClick={() => withdraw.mutate({ instrumentId: d.stock.instrumentId, date: d.date })}>
                          Withdraw
                        </button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </>
      )}
      {withdraw.isError && <ProblemNote error={withdraw.error} />}
      <form className="inline" onSubmit={submit} aria-label="Enter an earnings date">
        <label>
          Symbol
          <input value={symbol} onChange={(e) => setSymbol(e.target.value)} required maxLength={16} />
        </label>
        <label>
          Date (New York)
          <input type="date" value={date} onChange={(e) => setDate(e.target.value)} required aria-invalid={bad.includes('date')} />
        </label>
        <label>
          When
          <select value={timing} onChange={(e) => setTiming(e.target.value as EarningsTiming)}>
            {(Object.keys(TIMING_LABEL) as EarningsTiming[]).map((t) => (
              <option key={t} value={t}>
                {TIMING_LABEL[t]}
              </option>
            ))}
          </select>
        </label>
        <button type="submit" disabled={enter.isPending}>
          Enter date
        </button>
      </form>
      {enter.isError && <Note error={enter.error} />}
    </>
  )
}

function Actions() {
  const api = useApi()
  const qc = useQueryClient()
  const list = useQuery({ queryKey: ['corporate-actions'], queryFn: () => api.get<CorporateAction[]>('/api/v1/corporate-actions') })
  const [symbol, setSymbol] = useState('')
  const [kind, setKind] = useState<ActionKind>('SPLIT')
  const [exDate, setExDate] = useState('')
  const [ratio, setRatio] = useState('')
  const [cash, setCash] = useState('')
  const [payDate, setPayDate] = useState('')
  const record = useMutation({
    mutationFn: async () => {
      const s = await findStock(api, symbol)
      const body: NewCorporateAction =
        kind === 'SPLIT'
          ? { instrumentId: s.instrumentId, kind, exDate, splitRatio: ratio }
          : { instrumentId: s.instrumentId, kind, exDate, payDate, cashPerShare: cash, currency: 'USD' }
      return api.post<CorporateAction>('/api/v1/corporate-actions', body)
    },
    onSuccess: () => {
      setSymbol('')
      setExDate('')
      setRatio('')
      setCash('')
      setPayDate('')
      void qc.invalidateQueries({ queryKey: ['corporate-actions'] })
    },
  })
  const bad = refusedFields(record.error)
  return (
    <>
      <h2>Splits and dividends</h2>
      <p className="quiet">
        Enter each one once. A dividend is credited to Virtual on its pay date for the shares held at the close before its ex-date. A
        held stock is closed at the 3:30 call before a split. A held stock that opens more than 30% away with nothing entered here
        raises an alert, and its entries wait until you confirm.
      </p>
      {list.isPending ? (
        <p className="quiet">Loading…</p>
      ) : list.isError ? (
        <ProblemNote error={list.error} />
      ) : list.data.length === 0 ? (
        <p>None entered yet.</p>
      ) : (
        <table className="grid">
          <thead>
            <tr>
              <th scope="col">Ex-date</th>
              <th scope="col">Stock</th>
              <th scope="col">What</th>
            </tr>
          </thead>
          <tbody>
            {list.data.map((a) => (
              <tr key={a.actionId} data-testid="action">
                <td>{a.exDate}</td>
                <th scope="row">{a.stock.symbol}</th>
                <td>
                  {a.kind === 'SPLIT'
                    ? `Split: ${a.splitRatio ?? ''} new shares for each old one`
                    : `Dividend: ${a.cashPerShare ?? ''} ${a.currency ?? ''} a share, paid ${a.payDate ?? ''}`}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <form
        className="inline"
        aria-label="Enter a split or a dividend"
        onSubmit={(e) => {
          e.preventDefault()
          record.mutate()
        }}
      >
        <label>
          Symbol
          <input value={symbol} onChange={(e) => setSymbol(e.target.value)} required maxLength={16} />
        </label>
        <label>
          What
          <select value={kind} onChange={(e) => setKind(e.target.value as ActionKind)}>
            <option value="SPLIT">Split</option>
            <option value="DIVIDEND">Dividend</option>
          </select>
        </label>
        <label>
          Ex-date
          <input type="date" value={exDate} onChange={(e) => setExDate(e.target.value)} required aria-invalid={bad.includes('exDate')} />
        </label>
        {kind === 'SPLIT' ? (
          <label>
            New shares for each old one
            <input inputMode="decimal" value={ratio} onChange={(e) => setRatio(e.target.value)} required aria-invalid={bad.includes('splitRatio')} />
          </label>
        ) : (
          <>
            <label>
              USD a share
              <input inputMode="decimal" value={cash} onChange={(e) => setCash(e.target.value)} required aria-invalid={bad.includes('cashPerShare')} />
            </label>
            <label>
              Pay date
              <input type="date" value={payDate} onChange={(e) => setPayDate(e.target.value)} required aria-invalid={bad.includes('payDate')} />
            </label>
          </>
        )}
        <button type="submit" disabled={record.isPending}>
          Enter
        </button>
      </form>
      {record.isError && <Note error={record.error} />}
    </>
  )
}

const FILTER_FIELDS: { key: keyof ScannerSettings; label: string }[] = [
  { key: 'minPriceUsd', label: 'Lowest price (USD)' },
  { key: 'maxPriceUsd', label: 'Highest price (USD)' },
  { key: 'minAvgDollarVolumeUsd', label: 'Least 20-day average dollar volume (USD)' },
  { key: 'minAtrPct', label: 'Least 14-day ATR (% of price)' },
  { key: 'maxAtrPct', label: 'Most 14-day ATR (% of price)' },
]

function Filters({ env }: { env: Env }) {
  const api = useApi()
  const qc = useQueryClient()
  const current = useQuery({
    queryKey: ['scanner-settings', env],
    queryFn: () => api.get<ScannerSettings>(`/api/v1/env/${env}/scanner/settings`),
  })
  const [edit, setEdit] = useState<ScannerSettings | null>(null)
  const save = useMutation({
    mutationFn: (s: ScannerSettings) => api.put<ScannerSettings>(`/api/v1/env/${env}/scanner/settings`, s),
    onSuccess: (s) => {
      qc.setQueryData(['scanner-settings', env], s)
      void qc.invalidateQueries({ queryKey: ['suggestions'] })
      setEdit(null)
    },
  })
  const bad = refusedFields(save.error)
  if (current.isPending) return <p className="quiet">Loading the filters…</p>
  if (current.isError) return <ProblemNote error={current.error} />
  const s = edit ?? current.data
  const set = (patch: Partial<ScannerSettings>) => setEdit({ ...s, ...patch })
  return (
    <>
      <h2>The scanner’s filters</h2>
      <form
        className="inline"
        aria-label="Scanner filters"
        onSubmit={(e) => {
          e.preventDefault()
          save.mutate(s)
        }}
      >
        <label>
          Scans, in order
          <input
            value={s.scanCodes.join(', ')}
            onChange={(e) => set({ scanCodes: e.target.value.split(',').map((x) => x.trim()).filter((x) => x !== '') })}
            aria-invalid={bad.includes('scanCodes')}
          />
        </label>
        {FILTER_FIELDS.map((f) => (
          <label key={f.key}>
            {f.label}
            <input inputMode="decimal" value={String(s[f.key])} onChange={(e) => set({ [f.key]: e.target.value })} aria-invalid={bad.includes(f.key)} />
          </label>
        ))}
        <label>
          Leave out stocks reporting within (trading days)
          <input
            type="number"
            min={0}
            value={s.skipEarningsWithinDays}
            onChange={(e) => set({ skipEarningsWithinDays: Number(e.target.value) })}
            aria-invalid={bad.includes('skipEarningsWithinDays')}
          />
        </label>
        <label>
          Most suggestions a day
          <input type="number" min={1} value={s.maxSuggestions} onChange={(e) => set({ maxSuggestions: Number(e.target.value) })} aria-invalid={bad.includes('maxSuggestions')} />
        </label>
        <label>
          Universe cap, all environments (stocks)
          <input type="number" min={1} value={s.universeCap} onChange={(e) => set({ universeCap: Number(e.target.value) })} aria-invalid={bad.includes('universeCap')} />
        </label>
        <button type="submit" disabled={save.isPending || edit === null}>
          Save filters
        </button>
      </form>
      {save.isError && <ProblemNote error={save.error} />}
      {save.isSuccess && edit === null && (
        <p className="done" role="status">
          Saved. The next morning’s scan uses them.
        </p>
      )}
    </>
  )
}
