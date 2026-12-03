// The dashboard's pages. Every page lives under its environment, /virtual/..., /paper/... or /live/... (ENV-7).
import { Navigate, type RouteObject } from 'react-router'
import { NoSuchPage, Shell } from './components/Shell'
import { Alerts } from './pages/Alerts'
import { Audit } from './pages/Audit'
import { Backtest } from './pages/Backtest'
import { Calibration } from './pages/Calibration'
import { Health } from './pages/Health'
import { Journal } from './pages/Journal'
import { Overview } from './pages/Overview'
import { Promote } from './pages/Promote'
import { Reconciliation } from './pages/Reconciliation'
import { Review } from './pages/Review'
import { Scanner } from './pages/Scanner'
import { Settings } from './pages/Settings'
import { StockPage } from './pages/Stock'
import { Stocks } from './pages/Stocks'

export const routes: RouteObject[] = [
  // Nothing names an environment yet: start in Virtual, where no order can reach IBKR.
  { path: '/', element: <Navigate to="/virtual" replace /> },
  {
    path: '/:env',
    element: <Shell />,
    children: [
      { index: true, element: <Overview /> },
      { path: 'alerts', element: <Alerts /> },
      { path: 'stocks', element: <Stocks /> },
      { path: 'stocks/:symbol', element: <StockPage /> },
      { path: 'scanner', element: <Scanner /> },
      { path: 'journal', element: <Journal /> },
      { path: 'review', element: <Review /> },
      { path: 'promote', element: <Promote /> },
      { path: 'backtest', element: <Backtest /> },
      { path: 'calibration', element: <Calibration /> },
      { path: 'reconciliation', element: <Reconciliation /> },
      { path: 'health', element: <Health /> },
      { path: 'audit', element: <Audit /> },
      { path: 'settings', element: <Settings /> },
      { path: '*', element: <NoSuchPage /> },
    ],
  },
]
