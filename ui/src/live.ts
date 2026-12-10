// A stock's prices as they come (Doc 4, 4.5): the page follows its symbol on the service's one WebSocket, takes each
// `quote` as the newest price and each `bar` as a hint that the stored bars have grown. Events are hints and REST is
// the truth, so a lost connection costs nothing but freshness: the page says so and tries again.
import { useEffect, useRef, useState } from 'react'
import type { LivePrice, WsClientMessage, WsMessage } from './api/types.gen'

/** The first wait before connecting again, doubling to the longest. */
export const RETRY_MS = 1_000
export const RETRY_MAX_MS = 30_000

/** `http://host` → `ws://host/api/v1/ws`, and https to wss. */
export function socketUrl(origin: string): string {
  return `${origin.replace(/^http/, 'ws')}/api/v1/ws`
}

function isPrice(d: unknown, symbol: string): d is LivePrice {
  if (d === null || typeof d !== 'object') return false
  const p = d as Record<string, unknown>
  return p.symbol === symbol && typeof p.bid === 'string' && typeof p.ask === 'string' && typeof p.atUtc === 'string' && typeof p.label === 'string'
}

/** The newer of two prices; either may be missing. */
export function newer(a: LivePrice | null, b: LivePrice | null): LivePrice | null {
  if (a === null) return b
  if (b === null) return a
  return Date.parse(b.atUtc) >= Date.parse(a.atUtc) ? b : a
}

/**
 * Follows `symbol` while the page is open. `price` is the newest quote received, `connected` whether the socket is
 * open now, and `onBar` runs when one of the symbol's 1-minute bars is complete. `onOpen` runs each time the socket
 * has opened and followed the symbol: a price that came before that moment was not sent here, so the page asks the
 * quote route for the newest one.
 */
export function useLivePrice(
  symbol: string,
  onBar: () => void,
  onOpen: () => void = () => {},
  origin: string = window.location.origin,
): { price: LivePrice | null; connected: boolean } {
  const [price, setPrice] = useState<LivePrice | null>(null)
  const [connected, setConnected] = useState(false)
  const bar = useRef(onBar)
  bar.current = onBar
  const opened = useRef(onOpen)
  opened.current = onOpen

  useEffect(() => {
    setPrice(null)
    if (symbol === '' || typeof WebSocket === 'undefined') return
    let closed = false
    let socket: WebSocket | null = null
    let retry: ReturnType<typeof setTimeout> | null = null
    let wait = RETRY_MS

    const connect = () => {
      const ws = new WebSocket(socketUrl(origin))
      socket = ws
      ws.onopen = () => {
        wait = RETRY_MS
        setConnected(true)
        ws.send(JSON.stringify({ op: 'subscribe', symbols: [symbol] } satisfies WsClientMessage))
        opened.current()
      }
      ws.onmessage = (e) => {
        let m: WsMessage
        try {
          m = JSON.parse(String(e.data)) as WsMessage
        } catch {
          return
        }
        if (m.type === 'quote' && isPrice(m.data, symbol)) {
          const p = m.data
          setPrice((had) => newer(had, p))
        } else if (m.type === 'bar' && (m.data as { symbol?: unknown } | null)?.symbol === symbol) {
          bar.current()
        }
      }
      ws.onclose = () => {
        setConnected(false)
        if (closed) return
        retry = setTimeout(connect, wait)
        wait = Math.min(wait * 2, RETRY_MAX_MS)
      }
      // An error is followed by a close, which is where the retry starts.
      ws.onerror = () => {}
    }
    connect()

    return () => {
      closed = true
      if (retry !== null) clearTimeout(retry)
      socket?.close()
      setConnected(false)
    }
  }, [symbol, origin])

  return { price, connected }
}
