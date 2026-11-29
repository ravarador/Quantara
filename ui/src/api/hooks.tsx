// The API client and the signed-in user, shared by every page.
import { createContext, useContext, type ReactNode } from 'react'
import { MutationCache, QueryCache, QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query'
import { ApiError, createClient, isProblem, type Client } from './client'
import type { Me } from './types.gen'

const ClientContext = createContext<Client | null>(null)

export function useApi(): Client {
  const c = useContext(ClientContext)
  if (c === null) throw new Error('useApi needs an ApiProvider')
  return c
}

export const ME = ['me'] as const

/** The longest Retry-After a read waits out by itself. A longer one (a sign-in slow-down) is shown instead. */
export const RATE_RETRY_MAX_S = 5

/** A request turned away by the API's request rate (20 a second, Doc 4, 4.8) that may ask again soon. */
function brieflyLimited(e: unknown): e is ApiError {
  return isProblem(e, 'RATE_LIMITED') && (e.retryAfter ?? 1) <= RATE_RETRY_MAX_S
}

/** Waits out a short Retry-After, else backs off. */
function retryDelay(count: number, e: unknown): number {
  return brieflyLimited(e) ? (e.retryAfter ?? 1) * 1000 : Math.min(1000 * 2 ** count, 30_000)
}

/** A query client that signs the page out when any answer says the session has ended (AUTH_REQUIRED). */
export function makeQueryClient(): QueryClient {
  const qc: QueryClient = new QueryClient({
    queryCache: new QueryCache({ onError: (e) => signedOutBy(qc, e) }),
    mutationCache: new MutationCache({ onError: (e) => signedOutBy(qc, e) }),
    defaultOptions: {
      queries: {
        // A refused request isn't worth repeating, except a read turned away for the request rate, which asks again
        // once its Retry-After has passed; the pages poll where they need fresh data.
        retry: (count, e) => (brieflyLimited(e) ? count < 3 : !(e instanceof ApiError) && count < 2),
        retryDelay,
        refetchOnWindowFocus: false,
      },
      mutations: {
        // A change is sent again only when the request rate turned it away: the API refuses those before doing
        // anything (server.rs, rate_limit), so the change can't happen twice. Any other failure is shown.
        retry: (count, e) => brieflyLimited(e) && count < 3,
        retryDelay,
      },
    },
  })
  return qc
}

function signedOutBy(qc: QueryClient, e: unknown) {
  if (isProblem(e, 'AUTH_REQUIRED')) qc.setQueryData(ME, null)
}

export function ApiProvider({ client, queryClient, children }: { client?: Client; queryClient: QueryClient; children: ReactNode }) {
  return (
    <ClientContext.Provider value={client ?? createClient()}>
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    </ClientContext.Provider>
  )
}

/** Who is signed in: the user, null when nobody is, or an error when the service can't say (say, its database is away). */
export function useMe() {
  const api = useApi()
  return useQuery({
    queryKey: ME,
    queryFn: async (): Promise<Me | null> => {
      try {
        return await api.get<Me>('/api/v1/auth/me')
      } catch (e) {
        if (isProblem(e, 'AUTH_REQUIRED')) return null
        throw e
      }
    },
    staleTime: 60_000,
    refetchInterval: (q) => (q.state.status === 'error' ? 5_000 : false),
  })
}
