import { ScopedApiCache } from './apiCache'
import { buildCacheKey } from './cacheKey'
import { tokenFingerprint } from './sha256'
import type { ApiClient, ApiRequestOptions, ApiScope, SessionService } from './types'

export interface ApiClientOptions {
  featureId: string
  contractVersion: string
  session: SessionService
  /** `ctx.lifetime.signal`; every request is bound to it. */
  signal: AbortSignal
  /**
   * `ctx.lifetime.onDispose`. The client subscribes to `session.onChange` itself
   * (that is the §9 rule "session.onChange 触发时整体清空缓存"), and needs a way to
   * drop that subscription when the feature goes away. Omit it only in tests
   * whose client outlives the assertions.
   */
  onDispose?: (fn: () => void) => void
  /** Defaults to the page origin; overridden in tests. */
  fetchImpl?: typeof fetch
  /** `getApiBase()` equivalent: where the API lives, trailing slash trimmed. */
  apiBase(): string
  cache?: ScopedApiCache
  /** Called on 401 before the error is thrown (clears token + library). */
  onUnauthorized?(): void
}

const BODYLESS_METHODS = new Set(['GET', 'HEAD', 'OPTIONS'])

function methodOf(options?: ApiRequestOptions): string {
  return (options?.method || 'GET').toUpperCase()
}

/**
 * How a request should be cached:
 * - `undefined` → no caching (default for non-GET, and for GETs the caller opted
 *   out of with `cache: false`);
 * - otherwise GETs default to cacheable, everything else needs `cache: true`.
 */
function cachingEnabled(method: string, options?: ApiRequestOptions): boolean {
  if (options?.cache !== undefined) return options.cache
  return method === 'GET' || method === 'HEAD'
}

/**
 * Small stable hash so a POST with a body can share the cache without
 * stringifying the whole body into the key.
 */
function hashBody(body: unknown): string {
  if (body === undefined) return ''
  let text: string
  if (typeof body === 'string') {
    text = body
  } else if (body instanceof FormData) {
    // FormData iteration order is insertion order; include file names + sizes.
    const parts: string[] = []
    for (const [key, value] of body.entries()) {
      if (typeof value === 'string') parts.push(`${key}=${value}`)
      else parts.push(`${key}=file:${value.name}:${value.size}:${value.type}`)
    }
    text = parts.join('&')
  } else if (body instanceof URLSearchParams) {
    text = body.toString()
  } else {
    try {
      text = JSON.stringify(body)
    } catch {
      text = String(body)
    }
  }
  // Cheap 32-bit FNV-1a; collision risk is irrelevant here because the cache is
  // also scope- and URL-keyed.
  let hash = 0x811c9dc5
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i)
    hash = Math.imul(hash, 0x01000193) >>> 0
  }
  return hash.toString(16)
}

function isBodyInit(value: unknown): value is BodyInit {
  return (
    typeof value === 'string' ||
    (typeof Blob !== 'undefined' && value instanceof Blob) ||
    (typeof FormData !== 'undefined' && value instanceof FormData) ||
    (typeof URLSearchParams !== 'undefined' && value instanceof URLSearchParams) ||
    (typeof ArrayBuffer !== 'undefined' && value instanceof ArrayBuffer) ||
    (typeof ArrayBuffer !== 'undefined' && ArrayBuffer.isView(value)) ||
    (typeof ReadableStream !== 'undefined' && value instanceof ReadableStream)
  )
}

/**
 * Merge the lifetime signal with a caller-supplied one. `AbortSignal.any` is not
 * available on every target this app runs on (older Android WebView), so the
 * fallback is a controller that forwards whichever fires first.
 */
export function combineSignals(
  signals: Array<AbortSignal | undefined | null>,
): { signal: AbortSignal; cleanup: () => void } {
  const live = signals.filter((signal): signal is AbortSignal => !!signal)
  if (live.length === 0) {
    const controller = new AbortController()
    return { signal: controller.signal, cleanup: () => {} }
  }
  if (live.length === 1) return { signal: live[0], cleanup: () => {} }

  const anyFn = (AbortSignal as unknown as { any?: (signals: AbortSignal[]) => AbortSignal }).any
  if (typeof anyFn === 'function') {
    return { signal: anyFn(live), cleanup: () => {} }
  }

  const controller = new AbortController()
  const onAbort = () => {
    controller.abort((live.find(s => s.aborted) as AbortSignal | undefined)?.reason)
    cleanup()
  }
  const cleanup = () => {
    for (const signal of live) signal.removeEventListener('abort', onAbort)
  }
  for (const signal of live) {
    if (signal.aborted) {
      // Already-cancelled lifetime: the request must not even start.
      controller.abort(signal.reason)
      return { signal: controller.signal, cleanup: () => {} }
    }
    signal.addEventListener('abort', onAbort, { once: true })
  }
  return { signal: controller.signal, cleanup }
}

/**
 * Cached JSON client. See `03-contracts.md` §9:
 *
 * - cache key = `serverUrl | sha256(token)[:8] | activeLibrary | featureId |
 *   contractVersion | url`, all read at call time;
 * - identical in-flight keys are merged (single-flight);
 * - `session.onChange` clears the whole cache, tagged events invalidate by tag;
 * - **every** request is bound to `ctx.lifetime.signal`. This is the part the
 *   pre-SDK `api/client.ts` only did for one call site (`VideoPlayer.tsx:400`);
 *   F6's unload check depends on it actually happening.
 */
export function createApiClient(options: ApiClientOptions): ApiClient {
  const cache = options.cache ?? new ScopedApiCache()
  const fetchImpl = options.fetchImpl ?? ((...args: Parameters<typeof fetch>) => fetch(...args))

  const currentScope = (): ApiScope => ({
    serverUrl: options.session.serverUrl(),
    tokenFingerprint: tokenFingerprint(options.session.token()),
    activeLibrary: options.session.activeLibrary(),
    featureId: options.featureId,
    contractVersion: options.contractVersion,
  })

  const keyFor = (url: string, requestOptions?: ApiRequestOptions): string =>
    buildCacheKey({
      url,
      method: methodOf(requestOptions),
      scope: currentScope(),
      bodyHash:
        requestOptions?.body !== undefined ? hashBody(requestOptions.body) : undefined,
    })

  const performFetch = async (url: string, requestOptions: ApiRequestOptions = {}): Promise<Response> => {
    const method = methodOf(requestOptions)
    const headers: Record<string, string> = { ...(requestOptions.headers || {}) }
    if (!requestOptions.skipAuth) {
      const token = options.session.token()
      if (token) headers['Authorization'] = `Bearer ${token}`
    }

    let body: BodyInit | undefined
    if (!BODYLESS_METHODS.has(method) && requestOptions.body !== undefined) {
      if (isBodyInit(requestOptions.body)) {
        body = requestOptions.body
      } else {
        body = JSON.stringify(requestOptions.body)
        if (!headers['Content-Type']) headers['Content-Type'] = 'application/json'
      }
    }

    const { signal, cleanup } = combineSignals([options.signal, requestOptions.signal])
    try {
      return await fetchImpl(`${options.apiBase()}${url}`, {
        method,
        headers,
        body,
        signal,
        cache: 'no-store',
      })
    } finally {
      cleanup()
    }
  }

  const handleError = async (res: Response): Promise<never> => {
    if (res.status === 401) {
      options.onUnauthorized?.()
      throw new Error('Unauthorized')
    }
    const text = await res.text().catch(() => '')
    let message = text || res.statusText || `HTTP ${res.status}`
    try {
      const parsed = JSON.parse(text) as { detail?: unknown; error?: unknown }
      if (typeof parsed?.detail === 'string' && parsed.detail) message = parsed.detail
      else if (typeof parsed?.error === 'string' && parsed.error) message = parsed.error
      else if (parsed?.detail !== undefined) message = JSON.stringify(parsed.detail)
    } catch {
      // Plain-text body: keep it verbatim, the backend sends Chinese `detail`.
    }
    throw new Error(message)
  }

  const request = <T>(url: string, requestOptions: ApiRequestOptions = {}): Promise<T> => {
    const method = methodOf(requestOptions)
    // A cancelled lifetime rejects immediately; never start a doomed request.
    if (options.signal.aborted || requestOptions.signal?.aborted) {
      return Promise.reject(new DOMException('Aborted', 'AbortError'))
    }

    const cacheable = cachingEnabled(method, requestOptions) && requestOptions.cache !== false
    if (!cacheable) {
      return performFetch(url, requestOptions).then(async res => {
        if (!res.ok) await handleError(res)
        return (await res.json()) as T
      })
    }

    const key = keyFor(url, requestOptions)
    const cached = cache.get<T>(key)
    if (cached.hit) {
      // Copy-on-read would defeat the point of the cache; callers must treat
      // responses as immutable (same contract the old `cache.ts` had).
      return Promise.resolve(cached.value)
    }

    return cache.singleFlight(key, async () => {
      const res = await performFetch(url, requestOptions)
      if (!res.ok) await handleError(res)
      const data = (await res.json()) as T
      cache.set(key, data, requestOptions.tags ?? [])
      return data
    })
  }

  // §9: a session change (different account, different server, logout) must
  // never serve the previous scope's data. Clearing everything is the correct
  // hammer here — the cache is per feature and small by construction.
  const unsubscribeSession = options.session.onChange(() => cache.clear())
  if (options.onDispose) options.onDispose(unsubscribeSession)

  return {
    get scope() {
      return currentScope()
    },
    request,
    get: (url, requestOptions) => request(url, { ...requestOptions, method: 'GET' }),
    post: (url, body, requestOptions) => request(url, { ...requestOptions, method: 'POST', body }),
    put: (url, body, requestOptions) => request(url, { ...requestOptions, method: 'PUT', body }),
    delete: (url, body, requestOptions) => request(url, { ...requestOptions, method: 'DELETE', body }),
    fetchRaw: performFetch,
    cacheKey: keyFor,
    invalidate(tags) {
      cache.invalidate(tags)
    },
    clear() {
      cache.clear()
    },
    stats() {
      const stats = cache.stats()
      return { cached: stats.cached, inflight: stats.inflight }
    },
  }
}
