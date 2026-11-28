// The three environments (Doc 1, ENV-1 and ENV-7). Every page lives under one of them, /virtual/..., /paper/...
// or /live/..., so the page always knows which one it shows and says so.
import type { Env } from './api/types.gen'

export const ENVS: readonly Env[] = ['virtual', 'paper', 'live']

/** The URL's spelling, in lower case only, as the API takes it. Anything else is not an environment. */
export function parseEnv(text: string | undefined): Env | null {
  return ENVS.find((e) => e === text) ?? null
}

export const ENV_LABEL: Record<Env, string> = {
  virtual: 'VIRTUAL',
  paper: 'PAPER',
  live: 'LIVE',
}

export const ENV_NAME: Record<Env, string> = {
  virtual: 'Virtual',
  paper: 'Paper',
  live: 'Live',
}

/** What the badge says under the name, so nobody mistakes one environment for another. */
export const ENV_MEANING: Record<Env, string> = {
  virtual: 'Simulated money, never sent to IBKR',
  paper: "IBKR's paper account, no real money",
  live: 'Real money at IBKR',
}
