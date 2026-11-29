// The charts' arithmetic: clean ticks, labels two ticks never share, and tooltips that stay over the plot.
import { expect, test } from 'vitest'
import { tickLabels, ticks, tipPlace } from './Charts'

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
