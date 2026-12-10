// The stand-in's stocks, watchlists, approvals and bars, with the API's rules: search by symbol then name, names unique
// ignoring case, trading only with monitoring, and each environment's approvals its own. Tests read what was asked in
// `stockCalls`.
import { http, HttpResponse, ws, type HttpHandler, type WebSocketHandler } from 'msw'
import type {
  BarRow,
  Bars,
  BotRef,
  Env,
  Interval,
  NewApproval,
  Quote,
  Stock,
  StockSearch,
  UniverseEntry,
  UniverseView,
  Watchlist,
} from '../api/types.gen'
import { BASE, needsSession, problem } from './fixtures'

/** The stand-in's WebSocket, the symbols the pages asked to follow, and the open connections. */
const socket = ws.link('ws://127.0.0.1:8740/api/v1/ws')
export const followed: string[] = []
const sockets = new Set<{ send: (data: string) => void; close: () => void }>()
let pushed = 1

/** Sends a message to every open page, as the service does: `quote` and `bar` carry a symbol in their data. */
export function push(type: 'quote' | 'bar', data: unknown) {
  for (const c of sockets) c.send(JSON.stringify({ type, env: null, seq: pushed++, ts: '2026-03-01T15:00:00Z', data }))
}

/** Drops every connection, as a restart of the service does. */
export function dropSockets() {
  for (const c of [...sockets]) c.close()
}


export const TODAY = '2026-11-30'

function stock(n: number, symbol: string, exchange: string, currency: string, name: string | null): Stock {
  return { instrumentId: `50000000-0000-4000-8000-${String(n).padStart(12, '0')}`, symbol, exchange, currency, name }
}

export const STOCKS: Stock[] = [
  stock(1, 'AAPL', 'NASDAQ', 'USD', 'Apple Inc'),
  stock(2, 'MSFT', 'NASDAQ', 'USD', 'Microsoft Corp'),
  stock(3, 'SHOP', 'NYSE', 'USD', 'Shopify Inc'),
  stock(4, 'SHOP', 'TSX', 'CAD', 'Shopify Inc'),
  stock(5, 'NVDA', 'NASDAQ', 'USD', 'NVIDIA Corp'),
]
export const [AAPL, MSFT, SHOP_US, SHOP_CA] = STOCKS as [Stock, Stock, Stock, Stock]

export const BOTS: Record<Env, BotRef[]> = {
  // By name, as the API sorts them.
  virtual: [
    { botId: '60000000-0000-4000-8000-000000000002', name: 'Comparison', status: 'CREATED' },
    { botId: '60000000-0000-4000-8000-000000000001', name: 'Virtual momentum', status: 'RUNNING' },
  ],
  paper: [{ botId: '60000000-0000-4000-8000-000000000003', name: 'Paper momentum', status: 'RUNNING' }],
  live: [{ botId: '60000000-0000-4000-8000-000000000004', name: 'Live momentum', status: 'PAUSED' }],
}

/** A day's bars for a chart: closes 100, 101, 102… so the averages are easy to work out. */
export function dayBars(count: number, interval: Interval = '1d'): BarRow[] {
  return Array.from({ length: count }, (_, i) => {
    const close = 100 + i
    const start =
      interval === '1d'
        ? new Date(Date.UTC(2026, 0, 1 + i)).toISOString().replace('.000', '')
        : new Date(Date.UTC(2026, 10, 27, 14, 30) + i * (interval === '1m' ? 60_000 : 5_000)).toISOString().replace('.000', '')
    const avg = (n: number) => (i + 1 >= n ? String(close - (n - 1) / 2) : null)
    return {
      startUtc: start,
      open: String(close - 1),
      high: String(close + 1),
      low: String(close - 2),
      close: String(close),
      volume: String(1000 * (i + 1)),
      label: 'HISTORICAL',
      sma20: avg(20),
      sma50: avg(50),
      change: i === 0 ? null : '1',
      changePct: i === 0 ? null : (100 / (close - 1)).toFixed(2),
    }
  })
}

type State = {
  stocks: Stock[]
  lists: Watchlist[]
  entries: UniverseEntry[]
  bars: Record<string, BarRow[]>
  next: number
}

function fresh(): State {
  return { stocks: [...STOCKS], lists: [], entries: [], bars: { [AAPL.instrumentId]: dayBars(60) }, next: 1 }
}

let s = fresh()
export const stockCalls: string[] = []

export function resetStocks() {
  s = fresh()
  stockCalls.length = 0
  followed.length = 0
  sockets.clear()
  pushed = 1
}

export function setWatchlists(lists: Watchlist[]) {
  s.lists = lists
}

export function setEntries(entries: UniverseEntry[]) {
  s.entries = entries
}

export function setBars(stock: Stock, bars: BarRow[]) {
  s.bars[stock.instrumentId] = bars
}

export function entry(env: Env, stock: Stock, bot: BotRef, over: Partial<UniverseEntry> = {}): UniverseEntry {
  return {
    entryId: `70000000-0000-4000-8000-${String(s.next++).padStart(12, '0')}`,
    env,
    botId: bot.botId,
    botName: bot.name,
    stock,
    scope: 'standing',
    tradingDate: null,
    canMonitor: true,
    canTrade: true,
    approvedUtc: '2026-11-30T14:00:00Z',
    ...over,
  }
}

function id(n: number): string {
  return `80000000-0000-4000-8000-${String(n).padStart(12, '0')}`
}

function refused(detail: string, fields: string[]) {
  return HttpResponse.json(
    { type: 'about:blank', title: 'Bad request', status: 422, code: 'VALIDATION', detail, fields },
    { status: 422 },
  )
}

function listingOf(symbol: string, url: URL): Stock | Response {
  const exchange = url.searchParams.get('exchange')
  const currency = url.searchParams.get('currency')
  const all = s.stocks.filter(
    (x) =>
      x.symbol === symbol.toUpperCase() &&
      (exchange === null || x.exchange === exchange.toUpperCase()) &&
      (currency === null || x.currency === currency.toUpperCase()),
  )
  if (all.length === 0) return problem(404, 'NOT_FOUND', 'No such stock')
  if (all.length > 1) {
    const each = all.map((x) => `${x.exchange} in ${x.currency}`).join(' and ')
    return refused(`${symbol} is listed on ${each}: choose one with exchange and currency.`, ['exchange', 'currency'])
  }
  return all[0]!
}

export const stockHandlers: (HttpHandler | WebSocketHandler)[] = [
  http.get(`${BASE}/api/v1/instruments`, ({ request }) => {
    const url = new URL(request.url)
    const q = url.searchParams.get('q') ?? ''
    stockCalls.push(`search ${q}`)
    const lower = q.toLowerCase()
    const rank = (x: Stock) =>
      x.symbol.toLowerCase() === lower ? 0 : x.symbol.toLowerCase().startsWith(lower) ? 1 : (x.name ?? '').toLowerCase().includes(lower) ? 2 : 3
    const stocks = q === '' ? [] : s.stocks.filter((x) => rank(x) < 3).sort((a, b) => rank(a) - rank(b) || a.symbol.localeCompare(b.symbol))
    return needsSession() ?? HttpResponse.json({ q, stocks, more: false } satisfies StockSearch)
  }),
  http.post(`${BASE}/api/v1/instruments`, async ({ request }) => {
    const b = (await request.json()) as { symbol: string; exchange: string; currency: string; name?: string }
    stockCalls.push(`add ${JSON.stringify(b)}`)
    const symbol = b.symbol.trim().toUpperCase()
    if (!/^[A-Z0-9.-]{1,16}$/.test(symbol)) return refused(`The symbol must be up to 16 letters, digits, '.' or '-', not "${b.symbol}".`, ['symbol'])
    const added = stock(100 + s.next++, symbol, b.exchange.trim().toUpperCase(), b.currency, b.name?.trim() ?? null)
    if (s.stocks.some((x) => x.symbol === added.symbol && x.exchange === added.exchange && x.currency === added.currency))
      return refused(`${symbol} on ${added.exchange} in ${added.currency} is already there.`, ['symbol'])
    s.stocks.push(added)
    return HttpResponse.json(added, { status: 201 })
  }),
  http.get(`${BASE}/api/v1/watchlists`, () => needsSession() ?? HttpResponse.json(s.lists)),
  http.post(`${BASE}/api/v1/watchlists`, async ({ request }) => {
    const { name } = (await request.json()) as { name: string }
    stockCalls.push(`create ${name}`)
    const t = name.trim()
    if (s.lists.some((l) => l.name.toLowerCase() === t.toLowerCase())) return refused(`There is already a watchlist called "${t}".`, ['name'])
    const list: Watchlist = { watchlistId: id(s.next++), name: t, createdUtc: '2026-11-30T15:00:00Z', items: [] }
    s.lists = [...s.lists, list].sort((a, b) => a.name.localeCompare(b.name))
    return HttpResponse.json(list, { status: 201 })
  }),
  http.put(`${BASE}/api/v1/watchlists/:id`, async ({ params, request }) => {
    const { name } = (await request.json()) as { name: string }
    stockCalls.push(`rename ${String(params.id)} ${name}`)
    const list = s.lists.find((l) => l.watchlistId === params.id)
    if (list === undefined) return problem(404, 'NOT_FOUND', 'No such watchlist')
    if (s.lists.some((l) => l !== list && l.name.toLowerCase() === name.trim().toLowerCase()))
      return refused(`There is already a watchlist called "${name.trim()}".`, ['name'])
    list.name = name.trim()
    return new HttpResponse(null, { status: 204 })
  }),
  http.post(`${BASE}/api/v1/watchlists/:id/items`, async ({ params, request }) => {
    const { instrumentId } = (await request.json()) as { instrumentId: string }
    const list = s.lists.find((l) => l.watchlistId === params.id)
    const found = s.stocks.find((x) => x.instrumentId === instrumentId)
    stockCalls.push(`list-add ${list?.name ?? '?'} ${found?.symbol ?? '?'}`)
    if (list === undefined) return problem(404, 'NOT_FOUND', 'No such watchlist')
    if (found === undefined) return problem(404, 'NOT_FOUND', 'No such stock')
    if (!list.items.some((i) => i.stock.instrumentId === instrumentId)) list.items.push({ stock: found, addedUtc: '2026-11-30T15:01:00Z' })
    return new HttpResponse(null, { status: 204 })
  }),
  http.delete(`${BASE}/api/v1/watchlists/:id/items/:instrumentId`, ({ params }) => {
    const list = s.lists.find((l) => l.watchlistId === params.id)
    stockCalls.push(`list-remove ${list?.name ?? '?'} ${s.stocks.find((x) => x.instrumentId === params.instrumentId)?.symbol ?? '?'}`)
    if (list === undefined) return problem(404, 'NOT_FOUND', 'No such watchlist')
    list.items = list.items.filter((i) => i.stock.instrumentId !== params.instrumentId)
    return new HttpResponse(null, { status: 204 })
  }),
  http.get(`${BASE}/api/v1/env/:env/universe`, ({ params, request }) => {
    const env = params.env as Env
    const date = new URL(request.url).searchParams.get('date') ?? TODAY
    stockCalls.push(`universe ${env} ${date}`)
    const entries = s.entries.filter((e) => e.env === env && (e.scope === 'standing' || e.tradingDate === date))
    return needsSession() ?? HttpResponse.json({ env, date, today: TODAY, bots: BOTS[env], entries } satisfies UniverseView)
  }),
  http.post(`${BASE}/api/v1/env/:env/universe`, async ({ params, request }) => {
    const env = params.env as Env
    const b = (await request.json()) as NewApproval
    stockCalls.push(`approve ${env} ${JSON.stringify(b)}`)
    if (b.canTrade && !b.canMonitor) return refused('Trading a stock needs monitoring it too.', ['canTrade'])
    const bot = BOTS[env].find((x) => x.botId === b.botId)
    const found = s.stocks.find((x) => x.instrumentId === b.instrumentId)
    if (bot === undefined) return problem(404, 'NOT_FOUND', 'No such bot')
    if (found === undefined) return problem(404, 'NOT_FOUND', 'No such stock')
    if (b.date !== undefined && b.date < TODAY) return refused(`${b.date} has already passed in New York.`, ['date'])
    const scope = b.scope
    if (s.entries.some((e) => e.botId === b.botId && e.stock.instrumentId === b.instrumentId && e.scope === scope && e.tradingDate === (b.date ?? null)))
      return refused('This bot already has a standing approval for this stock.', ['instrumentId'])
    const e = entry(env, found, bot, { scope, tradingDate: b.date ?? null, canMonitor: b.canMonitor, canTrade: b.canTrade })
    s.entries.push(e)
    return HttpResponse.json(e, { status: 201 })
  }),
  http.put(`${BASE}/api/v1/env/:env/universe/:entryId`, async ({ params, request }) => {
    const p = (await request.json()) as { canMonitor: boolean; canTrade: boolean }
    stockCalls.push(`permissions ${String(params.env)} ${JSON.stringify(p)}`)
    const e = s.entries.find((x) => x.entryId === params.entryId)
    if (e === undefined) return problem(404, 'NOT_FOUND', 'No such approval')
    if (e.env !== params.env) return problem(409, 'ENV_MISMATCH', 'This approval belongs to another environment', `It belongs to ${e.env}`)
    if (p.canTrade && !p.canMonitor) return refused('Trading a stock needs monitoring it too.', ['canTrade'])
    e.canMonitor = p.canMonitor
    e.canTrade = p.canTrade
    return HttpResponse.json(e)
  }),
  http.delete(`${BASE}/api/v1/env/:env/universe/:entryId`, ({ params }) => {
    stockCalls.push(`revoke ${String(params.env)} ${String(params.entryId)}`)
    const e = s.entries.find((x) => x.entryId === params.entryId)
    if (e === undefined) return problem(404, 'NOT_FOUND', 'No such approval')
    s.entries = s.entries.filter((x) => x !== e)
    return new HttpResponse(null, { status: 204 })
  }),
  http.get(`${BASE}/api/v1/market/:symbol/bars`, ({ params, request }) => {
    const url = new URL(request.url)
    stockCalls.push(`bars ${String(params.symbol)} ${url.searchParams.toString()}`)
    const found = listingOf(String(params.symbol), url)
    if (found instanceof Response) return needsSession() ?? found
    const interval = (url.searchParams.get('interval') ?? '1d') as Interval
    const bars = interval === '1d' ? (s.bars[found.instrumentId] ?? []) : []
    return (
      needsSession() ??
      HttpResponse.json({
        stock: found,
        interval,
        from: url.searchParams.get('from'),
        to: url.searchParams.get('to'),
        bars,
        more: false,
      } satisfies Bars)
    )
  }),
  // The service's one WebSocket: it says hello, notes what each page follows, and sends what a test pushes.
  socket.addEventListener('connection', ({ client }) => {
    sockets.add(client)
    client.send(JSON.stringify({ type: 'hello', env: null, seq: 0, ts: '2026-03-01T15:00:00Z', data: {} }))
    client.addEventListener('message', (e) => {
      const m = JSON.parse(String(e.data)) as { op: string; symbols?: string[] }
      if (m.op === 'subscribe') followed.push(...(m.symbols ?? []))
    })
    client.addEventListener('close', () => sockets.delete(client))
  }),
  http.get(`${BASE}/api/v1/market/:symbol/quote`, ({ params, request }) => {
    const found = listingOf(String(params.symbol), new URL(request.url))
    if (found instanceof Response) return needsSession() ?? found
    return (
      needsSession() ??
      HttpResponse.json({
        stock: found,
        available: false,
        reason: "No price has come from IBKR's market data for this stock since the service started.",
        price: null,
      } satisfies Quote)
    )
  }),
]
