import { vi } from 'vitest'
import { createFeatureContext } from '../../sdk/context/createFeatureContext'
import { createMutableSession, type MutableSession } from '../../sdk/context/session'
import { createScopedStorage } from '../../sdk/context/storage'
import type { StorageLike } from '../../sdk/context/storage'
import type { NavigationAdapter, NavigationInfo } from '../../sdk/context/types'

/** Deterministic `Storage` double; `strict` throws like a disabled browser store. */
export interface MemoryStorage extends StorageLike {
  readonly map: Map<string, string>
  readonly raw: Record<string, string>
}

export function createMemoryStorage(options: { strict?: boolean } = {}): MemoryStorage {
  const map = new Map<string, string>()
  return {
    map,
    get raw() {
      return Object.fromEntries(map)
    },
    getItem(key) {
      if (options.strict) throw new Error('storage disabled')
      return map.has(key) ? map.get(key)! : null
    },
    setItem(key, value) {
      if (options.strict) throw new Error('storage disabled')
      map.set(key, value)
    },
    removeItem(key) {
      if (options.strict) throw new Error('storage disabled')
      map.delete(key)
    },
  }
}

export interface FetchCall {
  url: string
  init: RequestInit
}

export interface MockFetchOptions {
  /** Delay (ms) before each response resolves. */
  latency?: number
  /** Build the JSON body for a request. */
  json?: (call: FetchCall) => unknown
  status?: number
}

/**
 * Minimal `fetch` double. It records every call (URL + init) so a test can
 * assert "how many requests" and "was the signal attached", which are the two
 * things F2's acceptance criteria are about.
 */
export function createMockFetch(options: MockFetchOptions = {}) {
  const calls: FetchCall[] = []
  const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const call: FetchCall = { url: String(input), init: init ?? {} }
    calls.push(call)
    const signal = call.init.signal
    if (signal?.aborted) throw new DOMException('Aborted', 'AbortError')
    if (options.latency) {
      // Honour the AbortSignal the way a real `fetch` does; the whole point of
      // the lifetime tests is that the signal actually reaches the transport.
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(resolve, options.latency)
        signal?.addEventListener(
          'abort',
          () => {
            clearTimeout(timer)
            reject(new DOMException('Aborted', 'AbortError'))
          },
          { once: true },
        )
      })
    }
    // Re-check: the abort may have happened between the timer firing and here.
    if (signal?.aborted) throw new DOMException('Aborted', 'AbortError')
    const status = options.status ?? 200
    const body = status === 200 ? (options.json ? options.json(call) : { ok: true, url: call.url }) : { detail: 'boom' }
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    })
  }) as unknown as typeof fetch

  return { fetchImpl, calls, mock: fetchImpl }
}

export function createSession(initial: {
  token?: string
  activeLibrary?: string
  serverUrl?: string
} = {}): MutableSession {
  return createMutableSession(initial)
}

export function createStorage(featureId = 'home') {
  const local = createMemoryStorage()
  const session = createMemoryStorage()
  const storage = createScopedStorage({ featureId, localStorage: local, sessionStorage: session })
  return { storage, local, session }
}

/** In-memory router double for CCR-001 tests. */
export function createNavigation(initial: Partial<NavigationInfo> = {}) {
  let current: NavigationInfo = {
    pathname: '/',
    search: '',
    state: null,
    ...initial,
  }
  const history: NavigationInfo[] = [{ ...current }]
  const listeners = new Set<(info: NavigationInfo) => void>()

  const adapter: NavigationAdapter = {
    navigate(to, options) {
      const [rawPath, rawSearch = ''] = to.split('?')
      const nextState = options?.state !== undefined ? options.state : null
      if (options?.replace) history.pop()
      current = {
        pathname: rawPath,
        search: rawSearch ? `?${rawSearch}` : '',
        state: nextState,
      }
      history.push({ ...current })
      // Deliberately notify even when only `state` changed: that is how the
      // settings-drawer / return-animation patterns work.
      for (const listener of [...listeners]) listener({ ...current })
    },
    current: () => ({ ...current }),
    subscribe(cb) {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
  }

  return { adapter, history, listenerCount: () => listeners.size }
}

export interface MakeContextOptions {
  featureId?: string
  session?: MutableSession
  latency?: number
  fetchImpl?: typeof fetch
  contractVersion?: string
  localStorage?: MemoryStorage
  sessionStorage?: MemoryStorage
  apiBase?: string
}

/**
 * A full `FeatureContext` with every shell dependency stubbed. Used by the tests
 * that care about the *wiring* (session → cache clear, event tags → invalidate,
 * dispose → unsubscribe) rather than a single module.
 */
export function makeContext(options: MakeContextOptions = {}) {
  const session = options.session ?? createSession({ token: 'tok-a', activeLibrary: '/lib/a', serverUrl: 'https://s1' })
  const local = options.localStorage ?? createMemoryStorage()
  const sessionStore = options.sessionStorage ?? createMemoryStorage()
  const mock = options.fetchImpl ? null : createMockFetch({ latency: options.latency })
  const navigation = createNavigation()
  const context = createFeatureContext({
    featureId: options.featureId ?? 'home',
    contractVersion: options.contractVersion ?? '1.0.0',
    session,
    navigation: navigation.adapter,
    storage: { localStorage: local, sessionStorage: sessionStore },
    fetchImpl: options.fetchImpl ?? mock!.fetchImpl,
    apiBase: () => options.apiBase ?? 'https://s1/api',
  })
  return { context, session, local, sessionStore, calls: mock?.calls ?? [], navigation }
}
