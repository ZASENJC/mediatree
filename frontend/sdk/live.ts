import { authHeaders } from './api/client'
import { getApiBase, getToken, registerSessionResetHandler, reportUnauthorized } from './api/session'

/**
 * `GET /api/events` 的唯一连接（NDJSON，用 fetch 才能带 Authorization）。
 * 有人订阅且页面可见时才连接：HTTP/1.1 下每个浏览器对同一主机只有 6 条连接，
 * 后台标签页不能一直占着。
 */
export type LiveStatus = 'off' | 'connecting' | 'open' | 'unsupported'

type Handler = (data: unknown) => void

const HEARTBEAT_TIMEOUT_MS = 45_000
const MAX_BACKOFF_MS = 30_000

const handlers = new Map<string, Set<Handler>>()
const statusListeners = new Set<(status: LiveStatus) => void>()
let status: LiveStatus = 'off'
let controller: AbortController | null = null
let retryTimer = 0
let failures = 0

function setStatus(next: LiveStatus) {
  if (status === next) return
  status = next
  statusListeners.forEach(listener => listener(next))
}

function dispatchLine(line: string) {
  if (!line.trim()) return
  let event: { type?: unknown; data?: unknown }
  try {
    event = JSON.parse(line)
  } catch {
    return
  }
  if (typeof event.type !== 'string') return
  handlers.get(event.type)?.forEach(handler => handler(event.data))
}

async function readLines(body: ReadableStream<Uint8Array>, alive: () => void) {
  const reader = body.getReader()
  const decoder = new TextDecoder()
  let buffer = ''
  for (;;) {
    const { done, value } = await reader.read()
    if (done) return
    alive()
    buffer += decoder.decode(value, { stream: true })
    const lines = buffer.split('\n')
    buffer = lines.pop() ?? ''
    lines.forEach(dispatchLine)
  }
}

async function connect() {
  const own = new AbortController()
  controller = own
  setStatus('connecting')
  let watchdog = 0
  const alive = () => {
    window.clearTimeout(watchdog)
    watchdog = window.setTimeout(() => own.abort(), HEARTBEAT_TIMEOUT_MS)
  }
  try {
    alive()
    const sent = getToken()
    const res = await fetch(`${getApiBase()}/events`, { headers: authHeaders(), signal: own.signal, cache: 'no-store' })
    if (res.status === 401) reportUnauthorized(sent)
    if ([401, 404, 405].includes(res.status)) {
      if (controller === own) setStatus('unsupported')
      return
    }
    if (res.ok && res.body && controller === own) {
      failures = 0
      setStatus('open')
      await readLines(res.body, alive)
    }
  } catch {
    // 断线与超时走下面的重连。
  } finally {
    window.clearTimeout(watchdog)
    if (controller === own) {
      controller = null
      if (status !== 'unsupported') {
        failures += 1
        setStatus('connecting')
        retryTimer = window.setTimeout(sync, Math.min(MAX_BACKOFF_MS, 1000 * 2 ** (failures - 1)))
      }
    }
  }
}

function disconnect() {
  window.clearTimeout(retryTimer)
  retryTimer = 0
  const current = controller
  controller = null
  current?.abort()
}

function sync() {
  const wanted = handlers.size > 0 && Boolean(getToken()) && !document.hidden
  if (!wanted) {
    disconnect()
    if (status !== 'unsupported') setStatus('off')
    return
  }
  if (controller || status === 'unsupported') return
  window.clearTimeout(retryTimer)
  void connect()
}

function onVisibilityChange() {
  failures = 0
  sync()
}

/** 订阅一种事件；返回取消函数。最后一个订阅者离开时断开连接。 */
export function onLiveEvent(type: string, handler: Handler): () => void {
  if (handlers.size === 0) document.addEventListener('visibilitychange', onVisibilityChange)
  const set = handlers.get(type) ?? new Set<Handler>()
  set.add(handler)
  handlers.set(type, set)
  sync()
  return () => {
    set.delete(handler)
    if (set.size === 0 && handlers.get(type) === set) handlers.delete(type)
    if (handlers.size === 0) {
      document.removeEventListener('visibilitychange', onVisibilityChange)
      sync()
    }
  }
}

export function liveStatus(): LiveStatus {
  return status
}

export function onLiveStatus(listener: (status: LiveStatus) => void): () => void {
  statusListeners.add(listener)
  return () => {
    statusListeners.delete(listener)
  }
}

registerSessionResetHandler(() => {
  disconnect()
  failures = 0
  setStatus('off')
  sync()
})
