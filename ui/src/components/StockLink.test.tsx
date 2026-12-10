// A stock's symbol links to its chart page from wherever a table names it.
import { expect, test } from 'vitest'
import { screen, within } from '@testing-library/react'
import { renderAt } from '../test/render'
import { signedIn } from '../test/fixtures'
import { chartPath } from './StockLink'

test('the chart address carries whatever of the listing is known', () => {
  expect(chartPath('paper', { symbol: 'AAPL', exchange: 'NASDAQ', currency: 'USD' })).toBe('/paper/stocks/AAPL?exchange=NASDAQ&currency=USD')
  expect(chartPath('virtual', { symbol: 'SHOP', currency: 'CAD' })).toBe('/virtual/stocks/SHOP?currency=CAD')
  expect(chartPath('live', { symbol: 'BRK B' })).toBe('/live/stocks/BRK%20B')
})

test('each journal row’s symbol opens that stock’s chart in the same environment', async () => {
  signedIn(true)
  renderAt('/paper/journal')
  const rows = await screen.findAllByTestId('trade')
  const link = within(rows[0]!).getByRole('link', { name: /^[A-Z]+$/ })
  expect(link.getAttribute('href')).toMatch(new RegExp(`^/paper/stocks/${link.textContent}\\?currency=(USD|CAD)$`))
})
