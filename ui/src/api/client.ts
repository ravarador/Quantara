// The one place the dashboard talks to tradingd. Every error from the API is RFC 9457 problem details (Doc 4).
import { z } from 'zod'
import type { Problem } from './types.gen'

const ProblemSchema = z.object({
  type: z.string(),
  title: z.string(),
  status: z.number(),
  code: z.string(),
  detail: z.string().nullable(),
})

export class ApiError extends Error {
  readonly problem: Problem
  constructor(problem: Problem) {
    super(problem.title)
    this.problem = problem
  }
}

export function createClient(base: string = window.location.origin) {
  async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await fetch(new URL(path, base), {
      method,
      credentials: 'same-origin',
      headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    const data: unknown = await res.json()
    if (!res.ok) {
      const p = ProblemSchema.safeParse(data)
      throw new ApiError(
        p.success ? p.data : { type: 'about:blank', title: res.statusText, status: res.status, code: 'unexpected', detail: null },
      )
    }
    return data as T
  }
  return {
    get: <T>(path: string) => call<T>('GET', path),
    post: <T>(path: string, body: unknown) => call<T>('POST', path, body),
  }
}
