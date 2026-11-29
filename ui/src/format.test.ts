import { expect, test } from 'vitest'
import { duration, groupDigits, money, newYork, shortHash, when } from './format'

test('amounts are grouped without passing through a float', () => {
  expect(groupDigits('25000.00')).toBe('25,000.00')
  expect(groupDigits('-1234567.891')).toBe('-1,234,567.891')
  expect(groupDigits('999')).toBe('999')
  // 2^53 + 1 would round as a number.
  expect(groupDigits('9007199254740993.01')).toBe('9,007,199,254,740,993.01')
  expect(groupDigits('1e5')).toBe('1e5')
  expect(money('0.10', 'CAD')).toBe('0.10 CAD')
  // What a float would round: past 2^53, and past three decimals.
  expect(money('9007199254740993.01', 'CAD')).toBe('9,007,199,254,740,993.01 CAD')
  expect(money('1234.5678', 'CAD')).toBe('1,234.5678 CAD')
})

test('durations round up to whole seconds, as the board counts', () => {
  expect(duration(1)).toBe('1 s')
  expect(duration(30_000)).toBe('30 s')
  expect(duration(60_000)).toBe('1 min')
  expect(duration(95_000)).toBe('1 min 35 s')
  expect(duration(3_600_000)).toBe('1 h')
  expect(duration(11_400_000)).toBe('3 h 10 min')
})

test('times show in the local zone, which the tests set to UTC', () => {
  expect(when('2026-11-28T13:00:00Z')).toBe('2026-11-28 13:00:00')
  expect(when('not a time')).toBe('not a time')
})

test('journal times are New York’s whatever the PC’s zone (UTC here), in winter and in summer', () => {
  expect(newYork('2026-11-28T04:59:59Z')).toBe('2026-11-27 23:59:59')
  expect(newYork('2026-11-28T05:00:00Z')).toBe('2026-11-28 00:00:00')
  expect(newYork('2026-07-01T03:59:59Z')).toBe('2026-06-30 23:59:59')
  expect(newYork('2026-07-01T13:30:00Z')).toBe('2026-07-01 09:30:00')
  // The hour the clocks go back happens twice; the second 1:30 is an hour after the first.
  expect(newYork('2026-11-01T05:30:00Z')).toBe('2026-11-01 01:30:00')
  expect(newYork('2026-11-01T06:30:00Z')).toBe('2026-11-01 01:30:00')
  expect(newYork('not a time')).toBe('not a time')
})

test('hashes show their first 16 digits', () => {
  expect(shortHash('0123456789ABCDEF0123')).toBe('0123456789ABCDEF')
})
