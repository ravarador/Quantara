// How a refusal of an action that takes the PIN reads (Doc 4, 4.2): wrong, missing, or locked after five wrong ones.
import { ApiError, isProblem } from './api/client'
import { when } from './format'

/** The ISO time in a PIN_LOCKED refusal's detail ("Locked until 2026-11-30T15:15:00Z"). */
export function lockedUntil(e: ApiError): string | null {
  return /(\d{4}-\d\d-\d\dT[\d:.]+Z)/.exec(e.problem.detail ?? '')?.[1] ?? null
}

/** The sentence for a PIN refusal, and whether the PIN box should empty; null when `e` isn't about the PIN. */
export function pinRefusal(e: unknown): { text: string; clear: boolean } | null {
  if (isProblem(e, 'PIN_INVALID')) return { text: 'Wrong PIN. Five wrong PINs in a row lock PIN actions for 15 minutes.', clear: true }
  if (isProblem(e, 'PIN_REQUIRED')) return { text: 'This takes your PIN.', clear: false }
  if (isProblem(e, 'PIN_LOCKED')) {
    const until = lockedUntil(e)
    return { text: `PIN actions are locked${until === null ? '' : ` until ${when(until)}`} after 5 wrong PINs.`, clear: true }
  }
  return null
}
