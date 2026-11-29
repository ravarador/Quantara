// The Settings page's arithmetic: decimals compared as text, never as floating-point numbers, and the same ranges
// and directions as the API.
import { expect, test } from 'vitest'
import { canonical, compareDecimal, direction, edits, problemWith, toValue, valueText, draftOf } from './limits'
import { BROKER_DEFAULTS, FIELDS } from './test/limits'

const field = (key: string) => FIELDS.find((f) => f.key === key)!

test('a decimal is canonical without leading or trailing zeros, and nothing else is a decimal', () => {
  expect(['0.50', '020.5', '5', '5.000', '0', '00', ' 7.25 '].map(canonical)).toEqual(['0.5', '20.5', '5', '5', '0', '0', '7.25'])
  for (const bad of ['', '.5', '5.', '-1', '1e3', '1,000', '0x10', 'five', '1.2.3']) expect(canonical(bad)).toBeNull()
})

test('decimals compare digit by digit, past what a float holds exactly', () => {
  expect(compareDecimal('10', '9')).toBe(1)
  expect(compareDecimal('9.99', '10')).toBe(-1)
  expect(compareDecimal('0.5', '0.50'.replace(/0+$/, ''))).toBe(0)
  expect(compareDecimal('0.105', '0.1')).toBe(1)
  // 2^53 + 1 and 2^53 are the same float, not the same number.
  expect(compareDecimal('9007199254740993', '9007199254740992')).toBe(1)
  expect(compareDecimal('999999999999999.0002', '999999999999999.0001')).toBe(1)
})

test('the ranges are the database’s, on both sides of each edge', () => {
  const risk = field('riskPerTradePct')
  expect(problemWith(risk, '0')).not.toBeNull()
  expect(problemWith(risk, '0.01')).toBeNull()
  expect(problemWith(risk, '5')).toBeNull()
  expect(problemWith(risk, '5.01')).not.toBeNull()
  expect(problemWith(risk, '0.011')).toBe('Risk per trade can have at most 2 decimal places')
  const overnight = field('maxOvernightExposurePct')
  expect(problemWith(overnight, '0')).toBeNull()
  const cutoff = field('entryCutoffMinutes')
  expect(problemWith(cutoff, '0')).toBeNull()
  expect(problemWith(cutoff, '120')).toBeNull()
  expect(problemWith(cutoff, '121')).toBe('Entry cutoff must be from 0 to 120')
  expect(problemWith(cutoff, '1.5')).toBe('Entry cutoff must be a whole number')
  const order = field('maxOrderValueCad')
  expect(problemWith(order, '999999999999999')).toBeNull()
  expect(problemWith(order, '999999999999999.0001')).not.toBeNull()
  expect(problemWith(order, '0.0001')).toBeNull()
  expect(problemWith(field('allowWeekendHolds'), true)).toBeNull()
})

test('which way a change moves follows each limit: a lower minimum price or cutoff takes more risk', () => {
  expect(direction(field('maxOpenPositions'), 5, 6)).toBe('raise')
  expect(direction(field('maxOpenPositions'), 5, 4)).toBe('lower')
  expect(direction(field('minPriceUsd'), '5', '4.99')).toBe('raise')
  expect(direction(field('entryCutoffMinutes'), 15, 10)).toBe('raise')
  expect(direction(field('riskPerTradePct'), '0.5', '0.50')).toBeNull()
  expect(direction(field('allowWeekendHolds'), false, true)).toBe('raise')
  expect(direction(field('holdThroughEarnings'), true, false)).toBe('lower')
})

test('values are sent as the API spells them and shown with their units', () => {
  expect(toValue(field('riskPerTradePct'), '0.250')).toBe('0.25')
  expect(toValue(field('maxOpenPositions'), '07')).toBe(7)
  expect(toValue(field('allowWeekendHolds'), true)).toBe(true)
  expect(valueText(field('maxOrderValueCad'), '1234567.5')).toBe('1,234,567.5 CAD')
  expect(valueText(field('maxOpenPositions'), 5)).toBe('5')
  expect(valueText(field('holdThroughEarnings'), false)).toBe('Off')
  const draft = { ...draftOf(BROKER_DEFAULTS), maxOpenPositions: '3', riskPerTradePct: '0.50' }
  expect(edits(FIELDS, BROKER_DEFAULTS, draft).map((e) => [e.key, e.is, e.way])).toEqual([['maxOpenPositions', 3, 'lower']])
})
