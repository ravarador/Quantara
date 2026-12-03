// The one place the dashboard talks to tradingd. Every error from the API is RFC 9457 problem details (Doc 4).
import { z } from 'zod'
import type { Problem } from './types.gen'

// The page's Content-Security-Policy (default-src 'self') forbids eval. Zod would otherwise try new Function() to
// compile its parsers, and the browser would report a violation on every page.
z.config({ jitless: true })

const ProblemSchema = z.object({
  type: z.string(),
  title: z.string(),
  status: z.number(),
  code: z.string(),
  detail: z.string().nullable(),
  fields: z.array(z.string()).optional(),
})

export class ApiError extends Error {
  readonly problem: Problem
  /** Seconds to wait, from Retry-After, for RATE_LIMITED and DB_UNAVAILABLE (Doc 4, 4.7). */
  readonly retryAfter: number | null
  /** What the answer carried when it wasn't problem details, such as a refused promotion's verdict (409). */
  readonly body: unknown
  constructor(problem: Problem, retryAfter: number | null = null, body: unknown = null) {
    super(problem.title)
    this.problem = problem
    this.retryAfter = retryAfter
    this.body = body
  }
  get code(): string {
    return this.problem.code
  }
}

/** True when `e` is the API refusing with `code`. */
export function isProblem(e: unknown, code: string): e is ApiError {
  return e instanceof ApiError && e.problem.code === code
}

export function createClient(base: string = window.location.origin) {
  async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await fetch(new URL(path, base), {
      method,
      credentials: 'same-origin',
      headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    // 204 No Content, such as signing out, has no body to read.
    const text = await res.text()
    let data: unknown = null
    if (text !== '') {
      try {
        data = JSON.parse(text)
      } catch {
        data = null
      }
    }
    if (!res.ok) {
      const p = ProblemSchema.safeParse(data)
      const wait = Number(res.headers.get('Retry-After'))
      throw new ApiError(
        p.success ? p.data : { type: 'about:blank', title: res.statusText, status: res.status, code: 'unexpected', detail: null },
        Number.isFinite(wait) && wait > 0 ? wait : null,
        p.success ? null : data,
      )
    }
    return data as T
  }
  return {
    get: <T>(path: string) => call<T>('GET', path),
    post: <T>(path: string, body?: unknown) => call<T>('POST', path, body),
    put: <T>(path: string, body?: unknown) => call<T>('PUT', path, body),
    del: <T>(path: string, body?: unknown) => call<T>('DELETE', path, body),
  }
}

export type Client = ReturnType<typeof createClient>
