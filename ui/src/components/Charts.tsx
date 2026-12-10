// The charts, drawn as plain SVG: the review's equity by day (a line) and the result of each day's closed trades
// (columns up and down from zero), and a stock's stored bars with their moving averages and volume. Positions on the
// screen use numbers; every value the page shows is the API's string, so no amount is rounded through a float. Each
// chart has a tooltip on hover and on focus (the arrow keys move it), and a table with the same values.
import { useCallback, useId, useState, type KeyboardEvent, type PointerEvent, type RefCallback } from 'react'
import type { AccountEquity, BarRow, DayPnl, Interval } from '../api/types.gen'
import { groupDigits, newYork } from '../format'
import { signed, trades } from '../trades'

/** The drawing's width before its box is measured (and in tests, where nothing is laid out); its height is fixed. */
const WIDTH = 640
const H = 220
const PAD = { left: 64, right: 16, top: 12, bottom: 28 }
const SERIES = ['var(--series-1)', 'var(--series-2)', 'var(--series-3)']

/** Round ticks, at most 6, from one at or below `lo` to one at or above `hi`, so the gridlines frame every mark. */
export function ticks(lo: number, hi: number): number[] {
  if (!(hi > lo)) return [lo]
  const raw = (hi - lo) / 4
  const mag = 10 ** Math.floor(Math.log10(raw))
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? raw
  const out: number[] = []
  const last = Math.ceil(hi / step - 1e-9) * step
  for (let t = Math.floor(lo / step + 1e-9) * step; t <= last + step / 1e6; t += step) out.push(Number(t.toPrecision(12)))
  return out
}

/** How an axis's ticks read: "25K" when every tick is a whole thousand of a large amount, else every digit, so two
 * ticks never read the same ("100,500" and "101,000", not "101K" twice). */
export function tickLabels(ts: number[]): (t: number) => string {
  const thousands = ts.some((t) => Math.abs(t) >= 10_000) && ts.every((t) => t % 1000 === 0)
  return (t) =>
    thousands ? `${t < 0 ? '-' : ''}${groupDigits(String(Math.abs(t) / 1000))}K` : groupDigits(String(Math.round(t * 100) / 100))
}

/** Where a tooltip sits over a point at `px` of `width`: centred on it, or kept inside the plot near either end. */
export function tipPlace(px: number, width: number): { left: string; transform: string } {
  const f = px / width
  return { left: `${f * 100}%`, transform: f < 0.25 ? 'translateX(0)' : f > 0.75 ? 'translateX(-100%)' : 'translateX(-50%)' }
}

/** The plot's width in pixels, so the drawing is never scaled and its text stays 11 px on a phone too. */
function useWidth(): [RefCallback<HTMLDivElement>, number] {
  const [width, setWidth] = useState(WIDTH)
  const ref = useCallback((el: HTMLDivElement | null) => {
    if (el === null || typeof ResizeObserver === 'undefined') return
    const watch = new ResizeObserver((entries) => {
      const w = Math.round(entries[0]?.contentRect.width ?? 0)
      if (w > 0) setWidth(Math.max(280, w))
    })
    watch.observe(el)
    return () => watch.disconnect()
  }, [])
  return [ref, width]
}

function scale(lo: number, hi: number, from: number, to: number) {
  const span = hi - lo || 1
  return (v: number) => from + ((v - lo) / span) * (to - from)
}

/** Moves a hovered index with the arrow keys, Home and End. */
function stepWith(e: KeyboardEvent, at: number | null, count: number): number | null {
  const i = at ?? -1
  switch (e.key) {
    case 'ArrowRight':
      return Math.min(count - 1, i + 1)
    case 'ArrowLeft':
      return Math.max(0, i < 0 ? count - 1 : i - 1)
    case 'Home':
      return 0
    case 'End':
      return count - 1
    case 'Escape':
      return null
    default:
      return at
  }
}

export function EquityChart({ accounts }: { accounts: AccountEquity[] }) {
  const id = useId()
  const [at, setAt] = useState<number | null>(null)
  const [plot, W] = useWidth()
  const dates = [...new Set(accounts.flatMap((a) => a.days.map((d) => d.date)))].sort()
  if (dates.length === 0) return <p className="quiet">No daily snapshots for these dates yet.</p>
  const values = accounts.flatMap((a) => a.days.map((d) => Number(d.equityCad)))
  const [lo, hi] = [Math.min(...values), Math.max(...values)]
  const pad = (hi - lo) * 0.1 || Math.abs(hi) * 0.01 || 1
  const yTicks = ticks(lo - pad, hi + pad)
  const tickText = tickLabels(yTicks)
  const [ylo, yhi] = [yTicks[0] ?? lo - pad, yTicks[yTicks.length - 1] ?? hi + pad]
  const x = (i: number) => (dates.length === 1 ? (PAD.left + W - PAD.right) / 2 : scale(0, dates.length - 1, PAD.left, W - PAD.right)(i))
  const y = scale(Math.min(ylo, lo - pad), Math.max(yhi, hi + pad), H - PAD.bottom, PAD.top)
  const point = (a: AccountEquity, date: string) => a.days.find((d) => d.date === date)
  const nearest = (e: PointerEvent<SVGSVGElement>) => {
    const box = e.currentTarget.getBoundingClientRect()
    const px = ((e.clientX - box.left) / (box.width || W)) * W
    let best = 0
    dates.forEach((_, i) => {
      if (Math.abs(x(i) - px) < Math.abs(x(best) - px)) best = i
    })
    setAt(best)
  }
  const many = accounts.length > 1
  const hovered = at === null ? null : (dates[at] ?? null)

  return (
    <figure className="chart">
      {many && (
        <ul className="legend" aria-label="Accounts">
          {accounts.map((a, i) => (
            <li key={a.accountId}>
              <svg width="16" height="4" aria-hidden="true">
                <line x1="0" y1="2" x2="16" y2="2" stroke={SERIES[i % SERIES.length]} strokeWidth="2" />
              </svg>
              {a.accountName}
            </li>
          ))}
        </ul>
      )}
      <div className="plot" ref={plot}>
        <svg
          viewBox={`0 0 ${W} ${H}`}
          role="img"
          aria-labelledby={`${id}-title`}
          tabIndex={0}
          onPointerMove={nearest}
          onPointerLeave={() => setAt(null)}
          onFocus={() => setAt((v) => v ?? dates.length - 1)}
          onBlur={() => setAt(null)}
          onKeyDown={(e) => setAt(stepWith(e, at, dates.length))}
          data-testid="equity-chart"
        >
          <title id={`${id}-title`}>
            Equity in CAD by day, {dates[0]} to {dates[dates.length - 1]}
          </title>
          {yTicks.map((t) => (
            <g key={t}>
              <line className="grid" x1={PAD.left} x2={W - PAD.right} y1={y(t)} y2={y(t)} />
              <text className="tick" x={PAD.left - 8} y={y(t) + 4} textAnchor="end">
                {tickText(t)}
              </text>
            </g>
          ))}
          {[0, dates.length - 1].filter((v, i, all) => all.indexOf(v) === i).map((i) => (
            <text key={i} className="tick" x={x(i)} y={H - 8} textAnchor={i === 0 && dates.length > 1 ? 'start' : 'end'}>
              {dates[i]}
            </text>
          ))}
          {hovered !== null && at !== null && <line className="crosshair" x1={x(at)} x2={x(at)} y1={PAD.top} y2={H - PAD.bottom} />}
          {accounts.map((a, s) => {
            const pts = dates
              .map((d, i) => ({ i, p: point(a, d) }))
              .filter((v): v is { i: number; p: NonNullable<typeof v.p> } => v.p !== undefined)
            const path = pts.map(({ i, p }, k) => `${k === 0 ? 'M' : 'L'}${x(i).toFixed(1)},${y(Number(p.equityCad)).toFixed(1)}`).join(' ')
            const last = pts[pts.length - 1]
            return (
              <g key={a.accountId}>
                <path d={path} fill="none" stroke={SERIES[s % SERIES.length]} strokeWidth="2" strokeLinejoin="round" strokeLinecap="round" />
                {last !== undefined && (
                  <circle className="end-dot" cx={x(last.i)} cy={y(Number(last.p.equityCad))} r="4" fill={SERIES[s % SERIES.length]} />
                )}
                {hovered !== null && at !== null && point(a, hovered) !== undefined && (
                  <circle className="end-dot" cx={x(at)} cy={y(Number(point(a, hovered)?.equityCad))} r="4" fill={SERIES[s % SERIES.length]} />
                )}
              </g>
            )
          })}
        </svg>
        {hovered !== null && at !== null && (
          <div className="tooltip" role="status" style={tipPlace(x(at), W)}>
            <div className="quiet">{hovered}</div>
            {accounts.map((a, s) => {
              const p = point(a, hovered)
              return (
                <div key={a.accountId} className="tip-row">
                  <svg width="12" height="4" aria-hidden="true">
                    <line x1="0" y1="2" x2="12" y2="2" stroke={SERIES[s % SERIES.length]} strokeWidth="2" />
                  </svg>
                  <strong>{p === undefined ? '—' : `${groupDigits(p.equityCad)} CAD`}</strong>
                  {many && <span className="quiet"> {a.accountName}</span>}
                </div>
              )
            })}
          </div>
        )}
      </div>
      <details>
        <summary>Show as a table</summary>
        <div className="scroll">
          <table className="grid" data-testid="equity-table">
            <thead>
              <tr>
                <th scope="col">Day</th>
                <th scope="col">Account</th>
                <th scope="col" className="number">
                  Equity
                </th>
                <th scope="col" className="number">
                  Trading P&amp;L
                </th>
                <th scope="col" className="number">
                  FX P&amp;L
                </th>
                <th scope="col" className="number">
                  Fees
                </th>
                <th scope="col" className="number">
                  Drawdown
                </th>
              </tr>
            </thead>
            <tbody>
              {accounts.flatMap((a) =>
                a.days.map((d) => (
                  <tr key={`${a.accountId}-${d.date}`}>
                    <td>{d.date}</td>
                    <td>{a.accountName}</td>
                    <td className="number">{groupDigits(d.equityCad)}</td>
                    <td className="number">{signed(d.tradingPnlCad)}</td>
                    <td className="number">{signed(d.fxPnlCad)}</td>
                    <td className="number">{groupDigits(d.feesCad)}</td>
                    <td className="number">{d.drawdownPct} %</td>
                  </tr>
                )),
              )}
            </tbody>
          </table>
        </div>
      </details>
    </figure>
  )
}

export function DailyChart({ days }: { days: DayPnl[] }) {
  const id = useId()
  const [at, setAt] = useState<number | null>(null)
  const [plot, W] = useWidth()
  if (days.length === 0) return <p className="quiet">No closed trades on these days.</p>
  const values = days.map((d) => Number(d.netCad))
  const yTicks = ticks(Math.min(0, ...values), Math.max(0, ...values))
  const tickText = tickLabels(yTicks)
  const [lo, hi] = [Math.min(0, ...values, ...yTicks), Math.max(0, ...values, ...yTicks)]
  const y = scale(lo, hi === lo ? lo + 1 : hi, H - PAD.bottom, PAD.top)
  const band = (W - PAD.left - PAD.right) / days.length
  const bar = Math.max(2, Math.min(24, band - 2))
  const cx = (i: number) => PAD.left + band * (i + 0.5)
  const zero = y(0)
  const hovered = at === null ? null : days[at]

  return (
    <figure className="chart">
      <div className="plot" ref={plot}>
        <svg
          viewBox={`0 0 ${W} ${H}`}
          role="img"
          aria-labelledby={`${id}-title`}
          tabIndex={0}
          onPointerLeave={() => setAt(null)}
          onFocus={() => setAt((v) => v ?? days.length - 1)}
          onBlur={() => setAt(null)}
          onKeyDown={(e) => setAt(stepWith(e, at, days.length))}
          data-testid="daily-chart"
        >
          <title id={`${id}-title`}>Net result in CAD of each day's closed trades</title>
          {yTicks.map((t) => (
            <g key={t}>
              <line className="grid" x1={PAD.left} x2={W - PAD.right} y1={y(t)} y2={y(t)} />
              <text className="tick" x={PAD.left - 8} y={y(t) + 4} textAnchor="end">
                {tickText(t)}
              </text>
            </g>
          ))}
          <line className="baseline" x1={PAD.left} x2={W - PAD.right} y1={zero} y2={zero} />
          {[0, days.length - 1].filter((v, i, all) => all.indexOf(v) === i).map((i) => (
            <text key={i} className="tick" x={cx(i)} y={H - 8} textAnchor={i === 0 && days.length > 1 ? 'start' : 'end'}>
              {days[i]?.date}
            </text>
          ))}
          {days.map((d, i) => {
            const v = Number(d.netCad)
            const top = y(Math.max(0, v))
            const height = Math.abs(y(v) - zero)
            const up = v >= 0
            const r = Math.min(4, height, bar / 2)
            const [x0, x1] = [cx(i) - bar / 2, cx(i) + bar / 2]
            // rounded at the data end only, square at the baseline
            const path = up
              ? `M${x0},${zero} V${top + r} Q${x0},${top} ${x0 + r},${top} H${x1 - r} Q${x1},${top} ${x1},${top + r} V${zero} Z`
              : `M${x0},${zero} V${zero + height - r} Q${x0},${zero + height} ${x0 + r},${zero + height} H${x1 - r} Q${x1},${zero + height} ${x1},${zero + height - r} V${zero} Z`
            return (
              <g key={d.date} className={at === i ? 'hovered' : undefined}>
                {height > 0 && <path d={path} fill={up ? 'var(--viz-up)' : 'var(--viz-down)'} />}
                <rect
                  className="hit"
                  x={cx(i) - band / 2}
                  y={PAD.top}
                  width={band}
                  height={H - PAD.top - PAD.bottom}
                  onPointerEnter={() => setAt(i)}
                  onPointerMove={() => setAt(i)}
                />
              </g>
            )
          })}
        </svg>
        {hovered !== null && hovered !== undefined && at !== null && (
          <div className="tooltip" role="status" style={tipPlace(cx(at), W)}>
            <div className="quiet">{hovered.date}</div>
            <div>
              <strong>{signed(hovered.netCad)} CAD</strong> <span className="quiet">from {trades(hovered.trades)}</span>
            </div>
          </div>
        )}
      </div>
      <p className="legend-note">
        <span className="swatch" style={{ background: 'var(--viz-up)' }} aria-hidden="true" /> a day that made money{' '}
        <span className="swatch" style={{ background: 'var(--viz-down)' }} aria-hidden="true" /> a day that lost money
      </p>
      <details>
        <summary>Show as a table</summary>
        <div className="scroll">
          <table className="grid" data-testid="daily-table">
            <thead>
              <tr>
                <th scope="col">Day</th>
                <th scope="col" className="number">
                  Trades
                </th>
                <th scope="col" className="number">
                  Net CAD
                </th>
              </tr>
            </thead>
            <tbody>
              {days.map((d) => (
                <tr key={d.date}>
                  <td>{d.date}</td>
                  <td className="number">{d.trades}</td>
                  <td className="number">{signed(d.netCad)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </figure>
  )
}

const PRICE_H = 220
const VOLUME_H = 64
const GAP = 22

/** Shows a bar's start: New York's date for a daily bar, its date and time for a shorter one. */
export function barTime(utc: string, interval: Interval): string {
  return interval === '1d' ? utc.slice(0, 10) : newYork(utc).slice(0, interval === '5s' ? 19 : 16)
}

/** A stock's stored bars: candles (or the close as a line, when they'd be thinner than 3 pixels) with the 20- and
 * 50-bar moving averages over the price, and the volume in a panel of its own below it, each on its own scale.
 * `draw` asks for the close as a filled line, or for candles where they fit; `averages` and `volume` leave those out. */
export function PriceChart({
  bars,
  interval,
  currency,
  draw,
  averages = true,
  volume = true,
}: {
  bars: BarRow[]
  interval: Interval
  currency: string
  draw?: 'line' | 'candles'
  averages?: boolean
  volume?: boolean
}) {
  const id = useId()
  const [at, setAt] = useState<number | null>(null)
  const [plot, W] = useWidth()
  if (bars.length === 0) return <p className="quiet">No stored bars for these dates.</p>
  const H = volume ? PRICE_H + GAP + VOLUME_H : PRICE_H + 20
  const prices = bars.flatMap((b) => [Number(b.low), Number(b.high), ...(averages ? [b.sma20, b.sma50] : []).filter((v): v is string => v !== null).map(Number)])
  const [lo, hi] = [Math.min(...prices), Math.max(...prices)]
  const pad = (hi - lo) * 0.05 || hi * 0.01 || 1
  const yTicks = ticks(lo - pad, hi + pad)
  const y = scale(yTicks[0] ?? lo - pad, yTicks[yTicks.length - 1] ?? hi + pad, PRICE_H - PAD.bottom + 16, PAD.top)
  const vMax = Math.max(...bars.map((b) => Number(b.volume)), 1)
  const vTop = PRICE_H + GAP
  const vy = (v: number) => H - 4 - (v / vMax) * (VOLUME_H - 8)
  const band = (W - PAD.left - PAD.right) / bars.length
  const cx = (i: number) => PAD.left + band * (i + 0.5)
  const candles = draw !== 'line' && band >= 3
  // The filled line takes the colour of the whole stretch: up when its last close is at or above its first.
  const filled = draw === 'line'
  const rising = Number(bars[bars.length - 1]?.close ?? 0) >= Number(bars[0]?.close ?? 0)
  const body = Math.max(1, Math.min(8, band - 2))
  const line = (pick: (b: BarRow) => string | null) =>
    bars
      .map((b, i) => ({ i, v: pick(b) }))
      .filter((p): p is { i: number; v: string } => p.v !== null)
      .map((p, k) => `${k === 0 ? 'M' : 'L'}${cx(p.i).toFixed(1)},${y(Number(p.v)).toFixed(1)}`)
      .join(' ')
  const nearest = (e: PointerEvent<SVGSVGElement>) => {
    const box = e.currentTarget.getBoundingClientRect()
    const px = ((e.clientX - box.left) / (box.width || W)) * W
    setAt(Math.max(0, Math.min(bars.length - 1, Math.floor((px - PAD.left) / band))))
  }
  const hovered = at === null ? null : (bars[at] ?? null)
  const first = bars[0]
  const last = bars[bars.length - 1]
  const tickText = (t: number) => groupDigits(String(Number(t.toPrecision(10))))
  const series = averages
    ? [
        { key: 'sma20', label: '20-bar average', color: 'var(--series-2)', d: line((b) => b.sma20) },
        { key: 'sma50', label: '50-bar average', color: 'var(--series-3)', d: line((b) => b.sma50) },
      ]
    : []
  const closeLine = line((b) => b.close)
  const floor = PRICE_H - PAD.bottom + 16

  return (
    <figure className="chart price-chart">
      <ul className="legend" aria-label="Lines">
        <li>
          {candles ? (
            <>
              <span className="swatch" style={{ background: 'var(--viz-up)' }} aria-hidden="true" />
              closed up
              <span className="swatch" style={{ background: 'var(--viz-down)' }} aria-hidden="true" />
              closed down
            </>
          ) : (
            <>
              <svg width="16" height="4" aria-hidden="true">
                <line x1="0" y1="2" x2="16" y2="2" className={filled ? (rising ? 'close-up' : 'close-down') : 'close-plain'} strokeWidth="2" />
              </svg>
              close
            </>
          )}
        </li>
        {series.map((s) => (
          <li key={s.key}>
            <svg width="16" height="4" aria-hidden="true">
              <line x1="0" y1="2" x2="16" y2="2" stroke={s.color} strokeWidth="2" />
            </svg>
            {s.label}
          </li>
        ))}
      </ul>
      <div className="plot" ref={plot}>
        <svg
          viewBox={`0 0 ${W} ${H}`}
          role="img"
          aria-labelledby={`${id}-title`}
          tabIndex={0}
          onPointerMove={nearest}
          onPointerLeave={() => setAt(null)}
          onFocus={() => setAt((v) => v ?? bars.length - 1)}
          onBlur={() => setAt(null)}
          onKeyDown={(e) => setAt(stepWith(e, at, bars.length))}
          data-testid="price-chart"
          data-drawn={candles ? 'candles' : 'line'}
        >
          <title id={`${id}-title`}>
            Price in {currency}
            {volume && ' and volume'}, {barTime(first?.startUtc ?? '', interval)} to {barTime(last?.startUtc ?? '', interval)}
          </title>
          {yTicks.map((t) => (
            <g key={t}>
              <line className="grid" x1={PAD.left} x2={W - PAD.right} y1={y(t)} y2={y(t)} />
              <text className="tick" x={PAD.left - 8} y={y(t) + 4} textAnchor="end">
                {tickText(t)}
              </text>
            </g>
          ))}
          {volume && (
            <text className="tick" x={PAD.left - 8} y={vTop + 10} textAnchor="end">
              Volume
            </text>
          )}
          {filled && (
            <defs>
              <linearGradient id={`${id}-fill`} x1="0" x2="0" y1="0" y2="1">
                <stop offset="0" className={rising ? 'fill-up' : 'fill-down'} stopOpacity="0.22" />
                <stop offset="1" className={rising ? 'fill-up' : 'fill-down'} stopOpacity="0" />
              </linearGradient>
            </defs>
          )}
          {filled && bars.length > 1 && (
            <path d={`${closeLine} L${cx(bars.length - 1).toFixed(1)},${floor} L${cx(0).toFixed(1)},${floor} Z`} fill={`url(#${id}-fill)`} data-testid="area" />
          )}
          {volume && <line className="baseline" x1={PAD.left} x2={W - PAD.right} y1={H - 4} y2={H - 4} />}
          {[0, bars.length - 1].filter((v, i, all) => all.indexOf(v) === i).map((i) => (
            <text key={i} className="tick" x={cx(i)} y={PRICE_H + 12} textAnchor={i === 0 && bars.length > 1 ? 'start' : 'end'}>
              {barTime(bars[i]?.startUtc ?? '', interval)}
            </text>
          ))}
          {hovered !== null && at !== null && <line className="crosshair" x1={cx(at)} x2={cx(at)} y1={PAD.top} y2={H - 4} />}
          {bars.map((b, i) => {
            const up = Number(b.close) >= Number(b.open)
            const v = Number(b.volume)
            return (
              <g key={b.startUtc} className={at === i ? 'hovered' : undefined}>
                {candles && (
                  <>
                    <line x1={cx(i)} x2={cx(i)} y1={y(Number(b.high))} y2={y(Number(b.low))} stroke={up ? 'var(--viz-up)' : 'var(--viz-down)'} strokeWidth="1" />
                    <rect
                      x={cx(i) - body / 2}
                      width={body}
                      y={Math.min(y(Number(b.open)), y(Number(b.close)))}
                      height={Math.max(1, Math.abs(y(Number(b.open)) - y(Number(b.close))))}
                      fill={up ? 'var(--viz-up)' : 'var(--viz-down)'}
                    />
                  </>
                )}
                {volume && v > 0 && (
                  <rect className="volume" x={cx(i) - Math.max(1, band - 1) / 2} width={Math.max(1, band - 1)} y={vy(v)} height={H - 4 - vy(v)} />
                )}
              </g>
            )
          })}
          {!candles && <path d={closeLine} fill="none" className={filled ? (rising ? 'close-up' : 'close-down') : 'close-plain'} strokeWidth="2" strokeLinejoin="round" data-testid="close-line" />}
          {series.map((s) => s.d !== '' && <path key={s.key} d={s.d} fill="none" stroke={s.color} strokeWidth="2" strokeLinejoin="round" data-testid={s.key} />)}
          {hovered !== null && at !== null && !candles && (
            <circle className={`end-dot ${filled ? (rising ? 'dot-up' : 'dot-down') : 'dot-plain'}`} cx={cx(at)} cy={y(Number(hovered.close))} r="4" />
          )}
        </svg>
        {hovered !== null && at !== null && (
          <div className="tooltip" role="status" style={tipPlace(cx(at), W)}>
            <div className="quiet">
              {barTime(hovered.startUtc, interval)}
              {interval !== '1d' && ' New York'}
            </div>
            <div>
              <strong>{groupDigits(hovered.close)}</strong> {currency}
              {hovered.change !== null && <span className="quiet"> {signedChange(hovered)}</span>}
            </div>
            <div className="quiet">
              open {groupDigits(hovered.open)} · high {groupDigits(hovered.high)} · low {groupDigits(hovered.low)}
            </div>
            <div className="quiet">volume {groupDigits(hovered.volume)}</div>
            {averages && (hovered.sma20 !== null || hovered.sma50 !== null) && (
              <div className="quiet">
                averages {hovered.sma20 === null ? '—' : groupDigits(hovered.sma20)} (20) · {hovered.sma50 === null ? '—' : groupDigits(hovered.sma50)} (50)
              </div>
            )}
          </div>
        )}
      </div>
      <details>
        <summary>Show as a table</summary>
        <div className="scroll">
          <table className="grid" data-testid="bars-table">
            <thead>
              <tr>
                <th scope="col">{interval === '1d' ? 'Day' : 'Bar (New York)'}</th>
                <th scope="col" className="number">
                  Open
                </th>
                <th scope="col" className="number">
                  High
                </th>
                <th scope="col" className="number">
                  Low
                </th>
                <th scope="col" className="number">
                  Close
                </th>
                <th scope="col" className="number">
                  Change
                </th>
                <th scope="col" className="number">
                  Volume
                </th>
                <th scope="col" className="number">
                  20-bar
                </th>
                <th scope="col" className="number">
                  50-bar
                </th>
              </tr>
            </thead>
            <tbody>
              {bars.map((b) => (
                <tr key={b.startUtc}>
                  <td className="nowrap">{barTime(b.startUtc, interval)}</td>
                  <td className="number">{groupDigits(b.open)}</td>
                  <td className="number">{groupDigits(b.high)}</td>
                  <td className="number">{groupDigits(b.low)}</td>
                  <td className="number">{groupDigits(b.close)}</td>
                  <td className="number">{b.change === null ? '—' : signedChange(b)}</td>
                  <td className="number">{groupDigits(b.volume)}</td>
                  <td className="number">{b.sma20 === null ? '—' : groupDigits(b.sma20)}</td>
                  <td className="number">{b.sma50 === null ? '—' : groupDigits(b.sma50)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </figure>
  )
}

/** "+1.25 (+0.54 %)": a bar's change from the bar before, as the API worked it out. */
export function signedChange(b: Pick<BarRow, 'change' | 'changePct'>): string {
  if (b.change === null) return '—'
  const plus = (v: string) => (v.startsWith('-') ? v : `+${v}`)
  return b.changePct === null ? plus(groupDigits(b.change)) : `${plus(groupDigits(b.change))} (${plus(b.changePct)} %)`
}
