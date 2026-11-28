// The environment badge on every page, and the red banner that stays on every Live page (ENV-7).
import type { Env } from '../api/types.gen'
import { ENV_LABEL, ENV_MEANING, ENV_NAME } from '../env'

export function EnvBadge({ env }: { env: Env }) {
  return (
    <span className={`env-badge env-badge-${env}`} data-testid="env-badge" data-env={env} aria-label={`Environment: ${ENV_NAME[env]}`}>
      <strong>{ENV_LABEL[env]}</strong>
      <span className="env-badge-meaning">{ENV_MEANING[env]}</span>
    </span>
  )
}

export function LiveBanner() {
  return (
    <div className="live-banner" data-testid="live-banner" role="note" aria-label="Live environment">
      LIVE: real money at IBKR. Every order placed from these pages is real.
    </div>
  )
}
