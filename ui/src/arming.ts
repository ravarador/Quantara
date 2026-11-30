// Live arming (ENV-5; Doc 4, 4.3): Live opens positions only while armed, with your PIN and ARM LIVE typed out, until
// 5:00 PM in New York or the next restart of the service. Every Live page shows it and asks for it again every few
// seconds, as the halts do, so a restart or 5:00 PM shows within moments.
import { useQuery } from '@tanstack/react-query'
import type { ArmingView } from './api/types.gen'
import { useApi } from './api/hooks'

export const ARMING = ['arming'] as const
export const ARMING_POLL_MS = 5_000
/** What you type to arm, exactly. */
export const CONFIRM = 'ARM LIVE'

/** Live's arming, while someone is signed in on a Live page. Asking isn't activity. */
export function useArming(enabled = true) {
  const api = useApi()
  return useQuery({
    queryKey: ARMING,
    queryFn: () => api.get<ArmingView>('/api/v1/env/live/arming'),
    refetchInterval: ARMING_POLL_MS,
    enabled,
  })
}
