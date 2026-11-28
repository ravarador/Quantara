// What every page inside an environment needs: which environment it shows, and a tab title that says so.
import { useEffect } from 'react'
import { useParams } from 'react-router'
import type { Env } from './api/types.gen'
import { ENV_LABEL, parseEnv } from './env'

/** The environment of the page; only for pages inside the shell, which has checked it. */
export function useEnv(): Env {
  const env = parseEnv(useParams().env)
  if (env === null) throw new Error('useEnv outside an environment')
  return env
}

/** The tab's title names the environment too: "LIVE · Health · Trading". */
export function usePageTitle(env: Env | null, page: string) {
  useEffect(() => {
    document.title = env === null ? `${page} · Trading` : `${ENV_LABEL[env]} · ${page} · Trading`
  }, [env, page])
}
