// How a refusal or an outage shows on a page (Doc 4, 4.7's "What the UI does").
import { ApiError } from '../api/client'

export function minutes(seconds: number): string {
  const m = Math.ceil(seconds / 60)
  return m <= 1 ? 'a minute' : `${m} minutes`
}

/** One sentence for the person at the screen. */
export function describeError(e: unknown): string {
  if (e instanceof ApiError) {
    switch (e.code) {
      case 'DB_UNAVAILABLE':
        return "The service can't reach its database right now. It keeps trying; this page will catch up when it answers."
      case 'RATE_LIMITED':
        return e.retryAfter ? `Too many requests. Wait ${minutes(e.retryAfter)} and try again.` : 'Too many requests. Wait a moment and try again.'
      case 'INTERNAL':
        return `Something went wrong in the service (${e.problem.detail ?? e.problem.title}). Its log has the details.`
      default:
        return e.problem.detail ? `${e.problem.title}: ${e.problem.detail}` : e.problem.title
    }
  }
  return "The service isn't answering. Check that tradingd is running."
}

export function ProblemNote({ error }: { error: unknown }) {
  return (
    <p className="problem" role="alert">
      {describeError(error)}
    </p>
  )
}
