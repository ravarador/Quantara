// The charts' arithmetic: clean ticks, labels two ticks never share, tooltips that stay over the plot, and how a
// stock's bars read and draw.
import { expect, test } from 'vitest'
import { cleanup, render, screen } from '@testing-library/react'
import { dayBars } from '../test/stocks'
import { barTime, PriceChart, signedChange, tickLabels, ticks, tipPlace } from './Charts'

test('ticks are round steps from at or below the lowest value to at or above the highest', () => {
  expect(ticks(0, 100)).toEqual([0, 25, 50, 75, 100])
  expect(ticks(-31.2, 42.11)).toEqual([-40, -20, 0, 20, 40, 60])
  expect(ticks(24_890, 25_410)).toEqual([24_800, 25_000, 25_200, 25_400, 25_600])
  expect(ticks(0.1, 0.3)).toEqual([0.1, 0.15, 0.2, 0.25, 0.3])
  expect(ticks(5, 5)).toEqual([5])
  for (const [lo, hi] of [[-31.2, 42.11], [99_850, 101_650], [3, 7], [-0.07, 0]] as const) {
    const t = ticks(lo, hi)
    expect(t[0]!).toBeLessThanOrEqual(lo)
    expect(t[t.length - 1]!).toBeGreaterThanOrEqual(hi)
    expect(t.length).toBeLessThanOrEqual(6)
  }
})

test('a large axis reads in thousands only when every tick is a whole thousand, so no two ticks read the same', () => {
  const coarse = ticks(20_000, 60_000)
  expect(coarse.map(tickLabels(coarse))).toEqual(['20K', '30K', '40K', '50K', '60K'])
  const fine = ticks(99_850, 101_650)
  const labels = fine.map(tickLabels(fine))
  expect(labels).toEqual(['99,500', '100,000', '100,500', '101,000', '101,500', '102,000'])
  expect(new Set(labels).size).toBe(labels.length)
  const small = ticks(-31.2, 42.11)
  expect(small.map(tickLabels(small))).toEqual(['-40', '-20', '0', '20', '40', '60'])
  expect(tickLabels([-20_000, 0, 20_000])(-20_000)).toBe('-20K')
  expect(tickLabels([0, 2.5, 5])(2.5)).toBe('2.5')
})

test('a tooltip is centred on its point, and kept inside the plot near either end', () => {
  expect(tipPlace(320, 640)).toEqual({ left: '50%', transform: 'translateX(-50%)' })
  expect(tipPlace(64, 640)).toEqual({ left: '10%', transform: 'translateX(0)' })
  expect(tipPlace(620, 640)).toEqual({ left: '96.875%', transform: 'translateX(-100%)' })
})

test('a bar reads in New York time within the day, and its change with a sign', () => {
  expect(barTime('2026-11-27T00:00:00Z', '1d')).toBe('2026-11-27')
  expect(barTime('2026-11-27T14:30:00Z', '1m')).toBe('2026-11-27 09:30')
  expect(barTime('2026-07-02T13:30:05Z', '5s')).toBe('2026-07-02 09:30:05')
  expect(signedChange({ change: '1.25', changePct: '0.54' })).toBe('+1.25 (+0.54 %)')
  expect(signedChange({ change: '-1234.5', changePct: '-2' })).toBe('-1,234.5 (-2 %)')
  expect(signedChange({ change: '0', changePct: null })).toBe('+0')
  expect(signedChange({ change: null, changePct: null })).toBe('—')
})

test('bars too thin for candles are drawn as the close, and an empty chart says so', () => {
  render(<PriceChart bars={dayBars(720, '5s')} interval="5s" currency="USD" />)
  const chart = screen.getByTestId('price-chart')
  expect(chart.getAttribute('data-drawn')).toBe('line')
  expect(chart.querySelectorAll('rect:not(.volume)')).toHaveLength(0)
  expect(screen.getByText('close')).toBeTruthy()
  expect(chart.querySelector('title')?.textContent).toBe('Price in USD and volume, 2026-11-27 09:30:00 to 2026-11-27 10:29:55')
  cleanup()
  render(<PriceChart bars={[]} interval="1d" currency="CAD" />)
  expect(screen.getByText('No stored bars for these dates.')).toBeTruthy()
})
