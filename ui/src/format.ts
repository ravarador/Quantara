// How numbers and times read on the pages. Money stays a string from the API to the screen, so no amount passes
// through a floating-point number (Doc 4: money is a decimal string).

/** "25000.00" → "25,000.00". Anything that isn't a plain decimal is shown as it came. */
export function groupDigits(amount: string): string {
  const m = /^(-?)(\d+)(\.\d+)?$/.exec(amount)
  if (m === null) return amount
  const [, sign, whole = '', fraction = ''] = m
  return `${sign}${whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',')}${fraction}`
}

export function money(amount: string, currency: string): string {
  return `${groupDigits(amount)} ${currency}`
}

/** An instant from the API, in this PC's time zone and the same on every locale: "2026-11-28 14:30:05". */
export function when(utc: string): string {
  const d = new Date(utc)
  if (Number.isNaN(d.getTime())) return utc
  const two = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`
}

const NEW_YORK = new Intl.DateTimeFormat('en-CA', {
  timeZone: 'America/New_York',
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
})

/** An instant from the API in New York's time, whatever this PC's zone: the clock of the trading session, which the
 * journal's session dates are on too. "2026-11-28 09:30:05". */
export function newYork(utc: string): string {
  const d = new Date(utc)
  if (Number.isNaN(d.getTime())) return utc
  const part = Object.fromEntries(NEW_YORK.formatToParts(d).map((p) => [p.type, p.value]))
  return `${part.year}-${part.month}-${part.day} ${part.hour}:${part.minute}:${part.second}`
}

/** A duration in milliseconds, rounded up the way the health board counts: "4 s", "2 min 5 s", "3 h 10 min". */
export function duration(ms: number): string {
  const s = Math.ceil(ms / 1000)
  if (s < 60) return `${s} s`
  const m = Math.floor(s / 60)
  if (m < 60) return s % 60 === 0 ? `${m} min` : `${m} min ${s % 60} s`
  const h = Math.floor(m / 60)
  return m % 60 === 0 ? `${h} h` : `${h} h ${m % 60} min`
}

/** The first 16 hex digits of a hash, as the 5:00 PM Telegram summary gives them (Doc 10, 10.4). */
export function shortHash(hex: string): string {
  return hex.slice(0, 16)
}
