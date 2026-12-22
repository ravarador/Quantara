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

test('a refused entry reads as words, its rule with the number the docs give it', () => {
  const details =
    '{"symbol":"NCLH","strategy":"ORB","rule":"S03_COSTS_TOO_HIGH","why":"getting in and out of 5 costs USD 0.85, over 20% of the planned profit of USD 3.10","limit_usd":"18.24","stop_usd":"17.93","target_usd":"18.86"}'
  expect(detailPairs(details)).toEqual([
    { key: 'Symbol', value: 'NCLH' },
    { key: 'Strategy', value: 'ORB' },
    { key: 'Rule', value: 'Costs too high (S03)' },
    { key: 'Why', value: 'getting in and out of 5 costs USD 0.85, over 20% of the planned profit of USD 3.10' },
    { key: 'Limit USD', value: '18.24' },
    { key: 'Stop USD', value: '17.93' },
    { key: 'Target USD', value: '18.86' },
  ])
})

test('an entry refused before its size and risk are worked out reads the same way', () => {
  const rule = (code: string) => detailPairs(JSON.stringify({ rule: code }))![0]!.value
  expect(rule('E01_NOT_ALLOWED_TODAY')).toBe('Not allowed today (E01)')
  expect(rule('E02_HOLDS_TOO_LONG')).toBe('Holds too long (E02)')
})

test("corrected balances read as each day's figure before and after", () => {
  const details =
    '{"why":"saved again after the close","equity_cad":{"2026-12-08":{"from":"960.5100","to":"997.8792"},"2026-12-09":{"from":"901.2800","to":"1001.0109"}}}'
  expect(detailPairs(details)).toEqual([
    { key: 'Why', value: 'saved again after the close' },
    { key: 'Equity CAD', value: '2026-12-08 from 960.5100 to 997.8792; 2026-12-09 from 901.2800 to 1001.0109' },
  ])
})

test('details that are not a JSON object are left to show as they are', () => {
  expect(detailPairs(null)).toBeNull()
  expect(detailPairs('')).toBeNull()
  expect(detailPairs('plain words')).toBeNull()
  expect(detailPairs('[1,2]')).toBeNull()
  expect(detailPairs('"text"')).toBeNull()
  expect(detailPairs('{broken')).toBeNull()
})
