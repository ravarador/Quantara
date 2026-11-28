import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { createBrowserRouter, RouterProvider } from 'react-router'
import { ApiProvider, makeQueryClient } from './api/hooks'
import { routes } from './app'
import './styles.css'

const router = createBrowserRouter(routes)

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <ApiProvider queryClient={makeQueryClient()}>
      <RouterProvider router={router} />
    </ApiProvider>
  </StrictMode>,
)
