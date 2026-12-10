// The audit page's plain words: codes and JSON details read as words, and anything else is left as it is.
import { expect, test } from 'vitest'
import { codeWords, detailPairs, keyWords } from './audit'

test('a code reads as words, keeping short forms in capitals', () => {
  expect(codeWords('SIGN_IN')).toBe('Sign in')
  expect(codeWords('BOT_PROMOTED')).toBe('Bot promoted')
  expect(codeWords('FX_ORDER_SENT')).toBe('FX order sent')
  expect(codeWords('USER')).toBe('User')
  expect(codeWords('Already words')).toBe('Already words')
  expect(codeWords('')).toBe('')
})

test('a key reads as words whichever way it is spelled', () => {
  expect(keyWords('fromValue')).toBe('From value')
  expect(keyWords('from_value')).toBe('From value')
  expect(keyWords('ibkrAccount')).toBe('IBKR account')
  expect(keyWords('pin')).toBe('PIN')
})

test('JSON details become pairs, and values read as words', () => {
  expect(detailPairs('{"username":"trader","via":"dashboard"}')).toEqual([
    { key: 'Username', value: 'trader' },
    { key: 'Via', value: 'dashboard' },
  ])
  expect(detailPairs('{"ok":true,"off":false,"none":null,"n":2.5,"list":["AAPL","MSFT"],"empty":""}')).toEqual([
    { key: 'Ok', value: 'Yes' },
    { key: 'Off', value: 'No' },
    { key: 'None', value: 'none' },
    { key: 'N', value: '2.5' },
    { key: 'List', value: 'AAPL, MSFT' },
    { key: 'Empty', value: '(empty)' },
  ])
  expect(detailPairs('{"limit":{"from":5,"to":4}}')).toEqual([{ key: 'Limit', value: 'from 5 to 4' }])
  expect(detailPairs('{"changes":{"maxOpenPositions":{"from":5,"to":4},"riskPct":{"from":"0.5","to":"0.4"}}}')).toEqual([
    { key: 'Changes', value: 'Max open positions from 5 to 4; Risk pct from 0.5 to 0.4' },
  ])
  expect(detailPairs('{"at":{"day":"Mon","n":1}}')).toEqual([{ key: 'At', value: 'Day Mon, N 1' }])
  expect(keyWords('effectiveFromUtc')).toBe('Effective from UTC')
  expect(detailPairs('{"rows":[{"a":1}]}')).toEqual([{ key: 'Rows', value: '[{"a":1}]' }])
})

test('details that are not a JSON object are left to show as they are', () => {
  expect(detailPairs(null)).toBeNull()
  expect(detailPairs('')).toBeNull()
  expect(detailPairs('plain words')).toBeNull()
  expect(detailPairs('[1,2]')).toBeNull()
  expect(detailPairs('"text"')).toBeNull()
  expect(detailPairs('{broken')).toBeNull()
})
