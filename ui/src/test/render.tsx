// Renders the dashboard at a path, with the real routes, the real query client and the real API client.
import { render } from '@testing-library/react'
import { createMemoryRouter, RouterProvider } from 'react-router'
import { ApiProvider, makeQueryClient } from '../api/hooks'
import { routes } from '../app'

export function renderAt(path: string) {
  const router = createMemoryRouter(routes, { initialEntries: [path] })
  const view = render(
    <ApiProvider queryClient={makeQueryClient()}>
      <RouterProvider router={router} />
    </ApiProvider>,
  )
  return { ...view, router }
}
