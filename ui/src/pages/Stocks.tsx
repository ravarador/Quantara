// The stocks screen (UNI-1 to UNI-3): find a stock by symbol or name, keep it on your watchlists, and approve it for
// one of this environment's bots, with monitoring and trading as separate permissions. Watchlists are the same in
// every environment; approvals are this environment's own. Nothing here buys or sells: taking a stock off a list or
// revoking it leaves its orders and positions as they are, and an open position is still managed to its exit.
import { useEffect, useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useSearchParams } from 'react-router'
import type { Env, NewApproval, Permissions, Scope, Stock, StockSearch, UniverseEntry, UniverseView, Watchlist } from '../api/types.gen'
import { ApiError } from '../api/client'
import { useApi } from '../api/hooks'
import { describeError, ProblemNote } from '../components/Problem'
import { ENV_NAME } from '../env'
import { when } from '../format'
import { useEnv, usePageTitle } from '../page'
import { EXCHANGES, lasts, listing, stockPath } from '../stocks'

/** How long the search waits after the last key before it asks. */
export const SEARCH_DELAY_MS = 250

const WATCHLISTS = ['watchlists'] as const

function useWatchlists() {
  const api = useApi()
  return useQuery({ queryKey: WATCHLISTS, queryFn: () => api.get<Watchlist[]>('/api/v1/watchlists') })
}

function useUniverse(env: Env, day: string) {
  const api = useApi()
  return useQuery({
    queryKey: ['universe', env, day],
    queryFn: () => api.get<UniverseView>(`/api/v1/env/${env}/universe${day === '' ? '' : `?date=${day}`}`),
    placeholderData: (previous) => previous,
  })
}

/** The fields a refusal names, so the form can mark them. */
function refusedFields(e: unknown): string[] {
  return e instanceof ApiError ? (e.problem.fields ?? []) : []
}

export function Stocks() {
  const env = useEnv()
  usePageTitle(env, 'Stocks')
  const [chosen, setChosen] = useState<Stock | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const approve = (s: Stock) => {
    setDone(null)
    setChosen(s)
  }
  return (
    <section className="stocks">
      <h1>{ENV_NAME[env]} stocks</h1>
      <p className="quiet">
        Find a stock, keep it on a watchlist, and approve it for one of {ENV_NAME[env]}’s bots. Watchlists are the same in all
        three environments; approvals belong to this one.
      </p>
      <Search env={env} onApprove={approve} />
      {chosen !== null && (
        <ApproveForm
          key={`${chosen.instrumentId}-${env}`}
          env={env}
          stock={chosen}
          onClose={(message) => {
            setChosen(null)
            setDone(message)
          }}
        />
      )}
      {done !== null && (
        <p className="done" role="status">
          {done}
        </p>
      )}
      <Approved env={env} />
      <Watchlists env={env} onApprove={approve} />
    </section>
  )
}

function Search({ env, onApprove }: { env: Env; onApprove: (s: Stock) => void }) {
  const api = useApi()
  const [params, setParams] = useSearchParams()
  const q = params.get('q') ?? ''
  const [text, setText] = useState(q)
  const [seen, setSeen] = useState(q)
  // The address changed by itself (back, or a link): the box follows it.
  if (q !== seen) {
    setSeen(q)
    setText(q)
  }
  useEffect(() => {
    if (text.trim() === q) return
    const t = setTimeout(() => {
      const next = new URLSearchParams(params)
      if (text.trim() === '') next.delete('q')
      else next.set('q', text.trim())
      setSeen(text.trim())
      setParams(next, { replace: true })
    }, SEARCH_DELAY_MS)
    return () => clearTimeout(t)
  }, [text, q, params, setParams])
  const found = useQuery({
    queryKey: ['stocks', q],
    queryFn: () => api.get<StockSearch>(`/api/v1/instruments?q=${encodeURIComponent(q)}`),
    enabled: q !== '',
    placeholderData: (previous) => previous,
  })
  const lists = useWatchlists()

  return (
    <>
      <h2>Search</h2>
      <form className="inline" role="search" onSubmit={(e) => e.preventDefault()}>
        <label>
          Symbol or company name
          <input type="search" value={text} onChange={(e) => setText(e.target.value)} maxLength={50} autoComplete="off" />
        </label>
      </form>
      {q === '' ? (
        <p className="quiet">Type a symbol, such as AAPL, or part of a name, such as Apple.</p>
      ) : found.isPending ? (
        <p className="quiet">Searching…</p>
      ) : found.isError ? (
        <ProblemNote error={found.error} />
      ) : found.data.stocks.length === 0 ? (
        <p>No stock matches “{found.data.q}”. If it trades, you can add it below.</p>
      ) : (
        <div className={found.isPlaceholderData ? 'scroll refreshing' : 'scroll'}>
          <table className="grid" data-testid="results">
            <thead>
              <tr>
                <th scope="col">Symbol</th>
                <th scope="col">Name</th>
                <th scope="col">Listing</th>
                <th scope="col">
                  <span className="visually-hidden">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {found.data.stocks.map((s) => (
                <tr key={s.instrumentId} data-testid="result">
                  <th scope="row">
                    <Link to={stockPath(env, s)}>{s.symbol}</Link>
                  </th>
                  <td>{s.name ?? '—'}</td>
                  <td className="nowrap">{listing(s)}</td>
                  <td>
                    <div className="actions">
                      <button type="button" onClick={() => onApprove(s)}>
                        Approve…
                      </button>
                      <AddToList stock={s} lists={lists.data ?? []} />
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {found.data.more && <p className="quiet">More stocks match. Type more of the symbol or name to narrow them down.</p>}
        </div>
      )}
      <AddByHand onAdded={(s) => setText(s.symbol)} />
    </>
  )
}

function AddToList({ stock, lists }: { stock: Stock; lists: Watchlist[] }) {
  const api = useApi()
  const qc = useQueryClient()
  const id = useId()
  const [list, setList] = useState('')
  const [said, setSaid] = useState<string | null>(null)
  const add = useMutation({
    mutationFn: (watchlistId: string) =>
      api.post<null>(`/api/v1/watchlists/${watchlistId}/items`, { instrumentId: stock.instrumentId }),
    onSuccess: (_, watchlistId) => {
      setSaid(`On ${lists.find((l) => l.watchlistId === watchlistId)?.name ?? 'the list'}`)
      void qc.invalidateQueries({ queryKey: WATCHLISTS })
    },
    onError: (e) => setSaid(describeError(e)),
  })
  if (lists.length === 0) return null
  const chosen = list === '' ? (lists[0]?.watchlistId ?? '') : list
  return (
    <form
      className="actions"
      onSubmit={(e) => {
        e.preventDefault()
        add.mutate(chosen)
      }}
    >
      <label htmlFor={id} className="visually-hidden">
        Watchlist for {stock.symbol}
      </label>
      <select id={id} value={chosen} onChange={(e) => setList(e.target.value)}>
        {lists.map((l) => (
          <option key={l.watchlistId} value={l.watchlistId}>
            {l.name}
          </option>
        ))}
      </select>
      <button type="submit" disabled={add.isPending}>
        Add to list
      </button>
      {said !== null && (
        <span className={add.isError ? 'problem' : 'quiet'} role="status">
          {said}
        </span>
      )}
    </form>
  )
}

function AddByHand({ onAdded }: { onAdded: (s: Stock) => void }) {
  const api = useApi()
  const qc = useQueryClient()
  const [symbol, setSymbol] = useState('')
  const [exchange, setExchange] = useState('NASDAQ')
  const [currency, setCurrency] = useState('USD')
  const [name, setName] = useState('')
  const [said, setSaid] = useState<string | null>(null)
  const listId = useId()
  const add = useMutation({
    mutationFn: () => api.post<Stock>('/api/v1/instruments', { symbol, exchange, currency, name: name.trim() === '' ? undefined : name }),
    onSuccess: (s) => {
      setSaid(`Added ${s.symbol} (${listing(s)}).`)
      setSymbol('')
      setName('')
      void qc.invalidateQueries({ queryKey: ['stocks'] })
      onAdded(s)
    },
    onError: () => setSaid(null),
  })
  const bad = refusedFields(add.error)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    add.mutate()
  }
  return (
    <details className="add-by-hand">
      <summary>Add a stock the search doesn’t find</summary>
      <p className="quiet">
        Until IBKR is connected (Phase 3), the search knows only the stocks stored here. Add one by its symbol and primary
        exchange, as IBKR names them.
      </p>
      <form className="inline" onSubmit={submit} aria-label="Add a stock">
        <label>
          Symbol
          <input value={symbol} onChange={(e) => setSymbol(e.target.value)} maxLength={16} required aria-invalid={bad.includes('symbol')} />
        </label>
        <label>
          Exchange
          <input
            value={exchange}
            onChange={(e) => setExchange(e.target.value)}
            list={listId}
            maxLength={16}
            required
            aria-invalid={bad.includes('exchange')}
          />
          <datalist id={listId}>
            {EXCHANGES.map((x) => (
              <option key={x} value={x} />
            ))}
          </datalist>
        </label>
        <label>
          Currency
          <select value={currency} onChange={(e) => setCurrency(e.target.value)} aria-invalid={bad.includes('currency')}>
            <option value="USD">USD</option>
            <option value="CAD">CAD</option>
          </select>
        </label>
        <label>
          Company name (optional)
          <input value={name} onChange={(e) => setName(e.target.value)} maxLength={200} aria-invalid={bad.includes('name')} />
        </label>
        <button type="submit" disabled={add.isPending}>
          Add stock
        </button>
      </form>
      {add.isError && <ProblemNote error={add.error} />}
      {said !== null && (
        <p className="done" role="status">
          {said}
        </p>
      )}
    </details>
  )
}

function ApproveForm({ env, stock, onClose }: { env: Env; stock: Stock; onClose: (message: string | null) => void }) {
  const api = useApi()
  const qc = useQueryClient()
  const universe = useUniverse(env, '')
  const today = universe.data?.today ?? ''
  const bots = universe.data?.bots ?? []
  const [bot, setBot] = useState('')
  const [scope, setScope] = useState<Scope>('day')
  const [day, setDay] = useState('')
  const [monitor, setMonitor] = useState(true)
  // Trading needs your say in Paper and Live: it starts off there, on in Virtual.
  const [trade, setTrade] = useState(env === 'virtual')
  const botId = bot === '' ? (bots[0]?.botId ?? '') : bot
  const date = day === '' ? today : day
  const save = useMutation({
    mutationFn: (body: NewApproval) => api.post<UniverseEntry>(`/api/v1/env/${env}/universe`, body),
    onSuccess: (e) => {
      void qc.invalidateQueries({ queryKey: ['universe', env] })
      onClose(`Approved ${e.stock.symbol} for ${e.botName}: ${lasts(e).toLowerCase()}, ${permissions(e)}.`)
    },
  })
  const bad = refusedFields(save.error)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    save.mutate({
      botId,
      instrumentId: stock.instrumentId,
      scope,
      ...(scope === 'day' ? { date } : {}),
      canMonitor: monitor,
      canTrade: monitor && trade,
    })
  }
  return (
    <form className="approve" onSubmit={submit} aria-label={`Approve ${stock.symbol}`}>
      <h3>
        Approve {stock.symbol} <span className="quiet">({listing(stock)})</span> for a {ENV_NAME[env]} bot
      </h3>
      {universe.isPending ? (
        <p className="quiet">Loading the bots…</p>
      ) : universe.isError ? (
        <ProblemNote error={universe.error} />
      ) : bots.length === 0 ? (
        <p>{ENV_NAME[env]} has no bots yet, so there is no bot to approve a stock for.</p>
      ) : (
        <>
          <label className="field">
            Bot
            <select value={botId} onChange={(e) => setBot(e.target.value)} aria-invalid={bad.includes('botId')}>
              {bots.map((b) => (
                <option key={b.botId} value={b.botId}>
                  {b.name}
                </option>
              ))}
            </select>
          </label>
          <fieldset>
            <legend>For how long</legend>
            <label>
              <input type="radio" name="scope" checked={scope === 'day'} onChange={() => setScope('day')} /> One trading day
            </label>
            <label>
              <input type="radio" name="scope" checked={scope === 'standing'} onChange={() => setScope('standing')} /> Standing,
              until you revoke it
            </label>
          </fieldset>
          {scope === 'day' && (
            <label className="field">
              Day (New York)
              <input type="date" value={date} min={today} onChange={(e) => setDay(e.target.value)} required aria-invalid={bad.includes('date')} />
            </label>
          )}
          <fieldset>
            <legend>What the bot may do</legend>
            <label>
              <input
                type="checkbox"
                checked={monitor}
                onChange={(e) => {
                  setMonitor(e.target.checked)
                  if (!e.target.checked) setTrade(false)
                }}
              />{' '}
              Monitor: watch its prices
            </label>
            <label>
              <input type="checkbox" checked={monitor && trade} disabled={!monitor} onChange={(e) => setTrade(e.target.checked)} /> Trade:
              open and close positions in it
            </label>
          </fieldset>
          {env === 'live' && monitor && trade && <p className="warn">In Live, Trade lets the bot trade this stock with real money.</p>}
          {save.isError && <ProblemNote error={save.error} />}
          <div className="actions">
            <button type="submit" disabled={save.isPending || botId === ''}>
              Approve
            </button>
            <button type="button" onClick={() => onClose(null)}>
              Cancel
            </button>
          </div>
        </>
      )}
    </form>
  )
}

function permissions(e: Pick<UniverseEntry, 'canMonitor' | 'canTrade'>): string {
  return e.canTrade ? 'monitor and trade' : e.canMonitor ? 'monitor only' : 'neither monitor nor trade'
}

function Approved({ env }: { env: Env }) {
  const [day, setDay] = useState('')
  const universe = useUniverse(env, day)
  return (
    <>
      <h2>Approved in {ENV_NAME[env]}</h2>
      <p className="quiet">
        What each bot may do with each stock. A day’s approval lasts that New York trading day. Revoking one never sells: an
        open position is still managed to its exit.
      </p>
      <form className="inline" onSubmit={(e) => e.preventDefault()}>
        <label>
          On the day
          <input type="date" value={day === '' ? (universe.data?.today ?? '') : day} onChange={(e) => setDay(e.target.value)} />
        </label>
        {day !== '' && (
          <button type="button" onClick={() => setDay('')}>
            Today
          </button>
        )}
      </form>
      {universe.isPending ? (
        <p className="quiet">Loading…</p>
      ) : universe.isError ? (
        <ProblemNote error={universe.error} />
      ) : universe.data.entries.length === 0 ? (
        <p>
          No stock is approved in {ENV_NAME[env]} for {universe.data.date}
          {universe.data.date === universe.data.today ? ' (today)' : ''}.
        </p>
      ) : (
        <div className={universe.isPlaceholderData ? 'scroll refreshing' : 'scroll'}>
          <table className="grid" data-testid="approved">
            <thead>
              <tr>
                <th scope="col">Stock</th>
                <th scope="col">Bot</th>
                <th scope="col">Lasts</th>
                <th scope="col">Monitor</th>
                <th scope="col">Trade</th>
                <th scope="col">
                  <span className="visually-hidden">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {universe.data.entries.map((e) => (
                <ApprovedRow key={e.entryId} env={env} entry={e} />
              ))}
            </tbody>
          </table>
        </div>
      )}
    </>
  )
}

function ApprovedRow({ env, entry }: { env: Env; entry: UniverseEntry }) {
  const api = useApi()
  const qc = useQueryClient()
  const [confirming, setConfirming] = useState(false)
  const [said, setSaid] = useState<string | null>(null)
  const refresh = () => qc.invalidateQueries({ queryKey: ['universe', env] })
  // While a change is on its way the boxes show what was asked; a refusal puts them back. This is set in the click
  // itself, so the box never flicks back to the old value before the request starts. Once the change is stored the
  // boxes show the answer until the list holds it too: the list hears of it a moment later (TanStack Query tells
  // its readers on the next turn), and the old value would show in between.
  const [asked, setAsked] = useState<Permissions | null>(null)
  const set = useMutation({
    mutationFn: (p: Permissions) => api.put<UniverseEntry>(`/api/v1/env/${env}/universe/${entry.entryId}`, p),
    onSuccess: (changed) => {
      setSaid(null)
      setAsked({ canMonitor: changed.canMonitor, canTrade: changed.canTrade })
      // The row shows the stored permissions at once, not the old ones until the list comes back.
      qc.setQueriesData<UniverseView>({ queryKey: ['universe', env] }, (v) =>
        v === undefined ? v : { ...v, entries: v.entries.map((e) => (e.entryId === changed.entryId ? changed : e)) },
      )
      void refresh()
    },
    onError: (e) => {
      setAsked(null)
      setSaid(describeError(e))
    },
  })
  const listHasIt = asked !== null && !set.isPending && entry.canMonitor === asked.canMonitor && entry.canTrade === asked.canTrade
  useEffect(() => {
    if (listHasIt) setAsked(null)
  }, [listHasIt])
  const shown = asked ?? entry
  const change = (p: Permissions) => {
    setAsked(p)
    set.mutate(p)
  }
  const revoke = useMutation({
    mutationFn: () => api.del<null>(`/api/v1/env/${env}/universe/${entry.entryId}`),
    onSuccess: () => void refresh(),
    onError: (e) => {
      setConfirming(false)
      setSaid(describeError(e))
    },
  })
  const busy = asked !== null || set.isPending || revoke.isPending
  const what = `${entry.stock.symbol} for ${entry.botName}`
  return (
    <tr data-testid="approval">
      <th scope="row">
        <Link to={stockPath(env, entry.stock)}>{entry.stock.symbol}</Link> <span className="quiet nowrap">{listing(entry.stock)}</span>
      </th>
      <td>{entry.botName}</td>
      <td className="nowrap">{lasts(entry)}</td>
      <td>
        <input
          type="checkbox"
          aria-label={`Monitor ${what}`}
          checked={shown.canMonitor}
          disabled={busy}
          onChange={(e) => change({ canMonitor: e.target.checked, canTrade: e.target.checked && entry.canTrade })}
        />
      </td>
      <td>
        <input
          type="checkbox"
          aria-label={`Trade ${what}`}
          checked={shown.canTrade}
          disabled={busy || !shown.canMonitor}
          onChange={(e) => change({ canMonitor: true, canTrade: e.target.checked })}
        />
      </td>
      <td>
        {confirming ? (
          <div className="actions confirm-row" role="group" aria-label={`Revoke ${what} in Live?`}>
            <span className="warn">Revoke in Live?</span>
            <button type="button" className="danger" onClick={() => revoke.mutate()} disabled={busy}>
              Revoke
            </button>
            <button type="button" onClick={() => setConfirming(false)}>
              Keep
            </button>
          </div>
        ) : (
          <button type="button" onClick={() => (env === 'live' ? setConfirming(true) : revoke.mutate())} disabled={busy}>
            Revoke
          </button>
        )}
        {said !== null && (
          <p className="problem" role="alert">
            {said}
          </p>
        )}
      </td>
    </tr>
  )
}

function Watchlists({ env, onApprove }: { env: Env; onApprove: (s: Stock) => void }) {
  const api = useApi()
  const qc = useQueryClient()
  const lists = useWatchlists()
  const [name, setName] = useState('')
  const create = useMutation({
    mutationFn: () => api.post<Watchlist>('/api/v1/watchlists', { name }),
    onSuccess: () => {
      setName('')
      void qc.invalidateQueries({ queryKey: WATCHLISTS })
    },
  })
  return (
    <>
      <h2>Watchlists</h2>
      <p className="quiet">The same lists in every environment. Taking a stock off a list never sells it or cancels its orders.</p>
      <form
        className="inline"
        aria-label="New watchlist"
        onSubmit={(e) => {
          e.preventDefault()
          create.mutate()
        }}
      >
        <label>
          New list
          <input value={name} onChange={(e) => setName(e.target.value)} maxLength={100} required aria-invalid={refusedFields(create.error).includes('name')} />
        </label>
        <button type="submit" disabled={create.isPending}>
          Create
        </button>
      </form>
      {create.isError && <ProblemNote error={create.error} />}
      {lists.isPending ? (
        <p className="quiet">Loading…</p>
      ) : lists.isError ? (
        <ProblemNote error={lists.error} />
      ) : lists.data.length === 0 ? (
        <p>No watchlists yet.</p>
      ) : (
        lists.data.map((l) => <OneList key={l.watchlistId} env={env} list={l} onApprove={onApprove} />)
      )}
    </>
  )
}

function OneList({ env, list, onApprove }: { env: Env; list: Watchlist; onApprove: (s: Stock) => void }) {
  const api = useApi()
  const qc = useQueryClient()
  const [renaming, setRenaming] = useState(false)
  const [name, setName] = useState(list.name)
  const [said, setSaid] = useState<string | null>(null)
  const refresh = () => qc.invalidateQueries({ queryKey: WATCHLISTS })
  const rename = useMutation({
    mutationFn: () => api.put<null>(`/api/v1/watchlists/${list.watchlistId}`, { name }),
    onSuccess: () => {
      setRenaming(false)
      void refresh()
    },
  })
  const remove = useMutation({
    mutationFn: (s: Stock) => api.del<null>(`/api/v1/watchlists/${list.watchlistId}/items/${s.instrumentId}`),
    onSuccess: (_, s) => {
      setSaid(`Took ${s.symbol} off ${list.name}. Its orders and positions are as they were.`)
      void refresh()
    },
    onError: (e) => setSaid(describeError(e)),
  })
  return (
    <div className="watchlist" data-testid="watchlist">
      {renaming ? (
        <form
          className="inline"
          aria-label={`Rename ${list.name}`}
          onSubmit={(e) => {
            e.preventDefault()
            rename.mutate()
          }}
        >
          <label>
            Name
            <input value={name} onChange={(e) => setName(e.target.value)} maxLength={100} required aria-invalid={refusedFields(rename.error).includes('name')} />
          </label>
          <button type="submit" disabled={rename.isPending}>
            Save
          </button>
          <button
            type="button"
            onClick={() => {
              setRenaming(false)
              setName(list.name)
              rename.reset()
            }}
          >
            Cancel
          </button>
          {rename.isError && <ProblemNote error={rename.error} />}
        </form>
      ) : (
        <h3>
          {list.name}
          <button type="button" className="link" onClick={() => setRenaming(true)}>
            Rename
          </button>
        </h3>
      )}
      {list.items.length === 0 ? (
        <p className="quiet">No stocks on this list yet. Add them from the search.</p>
      ) : (
        <div className="scroll">
          <table className="grid">
            <thead>
              <tr>
                <th scope="col">Symbol</th>
                <th scope="col">Name</th>
                <th scope="col">Listing</th>
                <th scope="col">Added</th>
                <th scope="col">
                  <span className="visually-hidden">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {list.items.map(({ stock: s, addedUtc }) => (
                <tr key={s.instrumentId} data-testid="item">
                  <th scope="row">
                    <Link to={stockPath(env, s)}>{s.symbol}</Link>
                  </th>
                  <td>{s.name ?? '—'}</td>
                  <td className="nowrap">{listing(s)}</td>
                  <td className="nowrap">{when(addedUtc)}</td>
                  <td>
                    <div className="actions">
                      <button type="button" onClick={() => onApprove(s)}>
                        Approve…
                      </button>
                      <button type="button" onClick={() => remove.mutate(s)} disabled={remove.isPending} aria-label={`Take ${s.symbol} off ${list.name}`}>
                        Take off
                      </button>
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {said !== null && (
        <p className={remove.isError ? 'problem' : 'quiet'} role="status">
          {said}
        </p>
      )}
    </div>
  )
}
