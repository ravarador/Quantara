// The stand-in tradingd's simulator settings (Settings → Simulator): the built-in defaults until a change with the
// PIN, which gets a version of its own; the same ranges as the service's, refused before the PIN is asked.
import { http, HttpResponse, type HttpHandler } from 'msw'
import type { SimulatorView } from '../api/types.gen'
import { PIN } from './alerts'
import { BASE, needsSession, problem } from './fixtures'

export function defaultSimulator(): SimulatorView {
  return {
    version: 'sim-2',
    isDefault: true,
    arrivalMs: 300,
    stopMs: 250,
    impactTicks: 1,
    queueFraction: '1',
    secRate: '0.0000206',
    tafPerShare: '0',
    tafMax: null,
    catPerShare: '0.000003',
    plan: 'TIERED',
  }
}

export const simulator: { view: SimulatorView; puts: Record<string, unknown>[] } = { view: defaultSimulator(), puts: [] }

export function resetSimulator() {
  simulator.view = defaultSimulator()
  simulator.puts.length = 0
}

const same = (a: SimulatorView, b: SimulatorView) =>
  JSON.stringify({ ...a, version: '', isDefault: false }) === JSON.stringify({ ...b, version: '', isDefault: false })

export const simulatorHandlers: HttpHandler[] = [
  http.get(`${BASE}/api/v1/simulator`, () => needsSession() ?? HttpResponse.json(simulator.view)),
  http.put(`${BASE}/api/v1/simulator`, async ({ request }) => {
    const refused = needsSession()
    if (refused) return refused
    const body = (await request.json()) as Record<string, unknown>
    simulator.puts.push(body)
    // 9999 ms stands for a value the page lets through and the service refuses.
    if (Number(body.arrivalMs) === 9_999)
      return HttpResponse.json(
        {
          type: 'about:blank',
          title: 'Bad request',
          status: 422,
          code: 'VALIDATION',
          detail: 'arrivalMs must be 0 to 10000 milliseconds',
          fields: ['arrivalMs'],
        },
        { status: 422 },
      )
    if (body.pin === undefined) return problem(403, 'PIN_REQUIRED', 'This action needs your PIN')
    if (body.pin !== PIN) return problem(403, 'PIN_INVALID', 'Wrong PIN')
    const n = (v: unknown) => String(Number(v))
    const next: SimulatorView = {
      version: '',
      isDefault: false,
      arrivalMs: Number(body.arrivalMs),
      stopMs: Number(body.stopMs),
      impactTicks: Number(body.impactTicks),
      queueFraction: n(body.queueFraction),
      secRate: n(body.secRate),
      tafPerShare: n(body.tafPerShare),
      tafMax: body.tafMax === null ? null : n(body.tafMax),
      catPerShare: n(body.catPerShare),
      plan: body.plan === 'FIXED' ? 'FIXED' : 'TIERED',
    }
    if (same(next, defaultSimulator())) simulator.view = defaultSimulator()
    else if (!same(next, simulator.view)) simulator.view = { ...next, version: 'sim-0a1b2c3d' }
    return HttpResponse.json(simulator.view)
  }),
]
