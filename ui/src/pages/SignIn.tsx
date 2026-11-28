// The sign-in page (Doc 4, 4.3): every page shows it while nobody is signed in, under that page's environment badge.
import { useRef, useState, type FormEvent } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { Env, LoginRequest, Me } from '../api/types.gen'
import { ME, useApi } from '../api/hooks'
import { isProblem } from '../api/client'
import { describeError, minutes } from '../components/Problem'
import { ENV_NAME } from '../env'
import { usePageTitle } from '../page'

/** What the person sees when a sign-in is refused (Doc 4, 4.7). */
export function signInRefusal(e: unknown): string {
  if (isProblem(e, 'LOGIN_FAILED')) return 'Wrong username or password.'
  if (isProblem(e, 'RATE_LIMITED')) {
    const wait = e.retryAfter === null ? 'a moment' : minutes(e.retryAfter)
    return `Too many wrong sign-ins. Wait ${wait} and try again.`
  }
  return describeError(e)
}

export function SignIn({ env }: { env: Env }) {
  usePageTitle(env, 'Sign in')
  const api = useApi()
  const qc = useQueryClient()
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const passwordBox = useRef<HTMLInputElement>(null)
  const signIn = useMutation({
    mutationFn: (req: LoginRequest) => api.post<Me>('/api/v1/auth/login', req),
    onSuccess: (me) => {
      // Anything fetched before the session ended is fetched again as the new session.
      void qc.invalidateQueries({ predicate: (q) => q.queryKey[0] !== ME[0] })
      qc.setQueryData(ME, me)
    },
    onError: () => {
      setPassword('')
      passwordBox.current?.focus()
    },
  })

  function submit(e: FormEvent) {
    e.preventDefault()
    if (signIn.isPending) return
    signIn.mutate({ username, password })
  }

  return (
    <section className="sign-in">
      <h1>Sign in</h1>
      <p className="quiet">You'll land on the {ENV_NAME[env]} page you asked for.</p>
      <form onSubmit={submit} aria-label="Sign in">
        <label>
          Username
          <input
            name="username"
            autoComplete="username"
            required
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            autoFocus
          />
        </label>
        <label>
          Password
          <input
            ref={passwordBox}
            name="password"
            type="password"
            autoComplete="current-password"
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </label>
        <button type="submit" disabled={signIn.isPending}>
          {signIn.isPending ? 'Signing in…' : 'Sign in'}
        </button>
        {signIn.isError && (
          <p className="problem" role="alert">
            {signInRefusal(signIn.error)}
          </p>
        )}
      </form>
    </section>
  )
}
