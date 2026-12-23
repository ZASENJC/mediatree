import { resolveStorage, type StorageLike } from './storage'
import type { DownloadUrlOptions, MediaService, SessionService } from './types'

export interface MediaServiceOptions {
  session: SessionService
  /** `getApiBase()` equivalent. */
  apiBase(): string
  /** Uncached POST; shares the api client's auth + lifetime wiring. */
  post<T>(url: string, body?: unknown, options?: { signal?: AbortSignal }): Promise<T>
  /** Only used for the URL builders; kept injectable for tests. */
  location?: { origin: string }
  now?(): number
  /** Defaults to `localStorage`; injected by tests. */
  storage?: StorageLike
  /**
   * `ctx.lifetime.onDispose`. The session subscription below is the fix for the
   * one subscription in `api/mediaUrls.ts:106` that never unsubscribed (S2 in
   * `specs/frontend-inventory.md`).
   */
  onDispose?: (fn: () => void) => void
}

/** Same 60 s margin `api/mediaUrls.ts` already used. */
const TOKEN_EXPIRY_MARGIN_SECONDS = 60

/** Paths that require a media token (`security.py` MEDIA_ROUTE_PREFIXES). */
const MEDIA_API_PREFIXES = [
  '/api/stream/',
  '/api/cover/',
  '/api/continue-cover/',
  '/api/episode-still/',
  '/api/thumbnail/',
  '/api/subtitle/',
  '/api/subtitle-file/',
  '/api/external-play/',
  '/api/media/',
]

export interface StoredMediaToken {
  token?: string
  expires_at?: number
  api_base?: string
}

/**
 * The `mediatree_media_token` JSON body is shared with the pre-SDK code
 * (`api/mediaUrls.ts`). `api_base` must keep being compared against the current
 * API base on **every** read: a token minted for server A is worthless on server
 * B and must be dropped (`05-data-compat.md` §5, OBS-5 — "correct behaviour, do
 * not optimise it away").
 */
export function readMediaTokenRecord(
  raw: string | null,
  apiBase: string,
  nowSeconds: number,
): StoredMediaToken | null {
  if (!raw) return null
  let parsed: StoredMediaToken
  try {
    parsed = JSON.parse(raw) as StoredMediaToken
  } catch {
    return null
  }
  if (!parsed || typeof parsed !== 'object') return null
  if (!parsed.token || typeof parsed.expires_at !== 'number') return null
  if (parsed.api_base !== apiBase) return null
  if (!(parsed.expires_at > nowSeconds + TOKEN_EXPIRY_MARGIN_SECONDS)) return null
  return parsed
}

function isMediaApiPath(pathname: string): boolean {
  return MEDIA_API_PREFIXES.some(prefix => pathname.startsWith(prefix))
}

/**
 * `ctx.media`.
 *
 * `ensureToken` keeps the single-flight semantics of the old
 * `mediaTokenPromise`: several feature packages asking at once must produce one
 * `POST /api/media-token`, because the backend mints one token per call and the
 * route is rate-limit sensitive.
 *
 * `downloadUrl` is DIFF-003: a plain `<a href>` cannot carry an `Authorization`
 * header, so the shell exchanges the session for a 60-second, single-use download
 * token and appends it as `?dl=`. The token is bound to `method + path` by the
 * gateway, so the method has to be part of the request that mints it.
 */
export function createMediaService(options: MediaServiceOptions): MediaService {
  const now = options.now ?? (() => Math.floor(Date.now() / 1000))
  // Same store the shell and the pre-SDK `api/mediaUrls.ts` use, so the key is
  // read back byte-identically whichever code path wrote it.
  const storage = options.storage ?? resolveStorage('local')
  let memoryToken = ''
  let memoryExpiresAt = 0
  let pending: Promise<string> | null = null

  const readStored = (): string => {
    if (memoryToken && memoryExpiresAt > now() + TOKEN_EXPIRY_MARGIN_SECONDS) return memoryToken
    try {
      const raw = storage.getItem('mediatree_media_token')
      const record = readMediaTokenRecord(raw, options.apiBase(), now())
      if (!record) {
        // Stale, foreign-server or structurally invalid: clear it so the next
        // read does not have to re-parse garbage (`api/mediaUrls.ts:21`).
        if (raw) storage.removeItem('mediatree_media_token')
        return ''
      }
      memoryToken = record.token!
      memoryExpiresAt = record.expires_at!
      return memoryToken
    } catch {
      return memoryToken
    }
  }

  const store = (token: string, expiresAt: number) => {
    memoryToken = token
    memoryExpiresAt = expiresAt
    try {
      // Key order matters for byte-compatibility with the pre-SDK writer.
      storage.setItem(
        'mediatree_media_token',
        JSON.stringify({ token, expires_at: expiresAt, api_base: options.apiBase() }),
      )
    } catch {
      // Storage disabled: memory values keep the session working.
    }
  }

  const clear = () => {
    memoryToken = ''
    memoryExpiresAt = 0
    pending = null
    try {
      storage.removeItem('mediatree_media_token')
    } catch {}
  }

  // A session change invalidates the media token (same wiring as
  // `registerSessionResetHandler(clearMediaToken)` in `api/mediaUrls.ts:106`),
  // but this time the subscription is released when the feature is disposed.
  const unsubscribeSession = options.session.onChange(clear)
  if (options.onDispose) options.onDispose(unsubscribeSession)

  const ensureToken = (force = false): Promise<string> => {
    if (!force) {
      const cached = readStored()
      if (cached) return Promise.resolve(cached)
    }
    if (pending) return pending
    pending = options
      .post<{ token: string; expires_at: number }>('/media-token', undefined, { signal: undefined })
      .then(data => {
        store(data.token, data.expires_at)
        return data.token
      })
      .finally(() => {
        pending = null
      })
    return pending
  }

  const appendToken = (url: string): string => {
    const token = readStored()
    if (!token || /[?&]token=/.test(url)) return url
    return `${url}${url.includes('?') ? '&' : '?'}token=${encodeURIComponent(token)}`
  }

  const resolve = (url: string): string => {
    if (!url) return url
    if (/^(https?:)?\/\//i.test(url) || url.startsWith('blob:') || url.startsWith('data:')) return url
    let resolved = url
    if (url === '/api') resolved = options.apiBase()
    else if (url.startsWith('/api/')) resolved = `${options.apiBase()}${url.slice(4)}`
    else resolved = url

    const origin = options.location?.origin ?? globalThis.location?.origin ?? 'http://localhost'
    try {
      const parsed = new URL(resolved, origin)
      return isMediaApiPath(parsed.pathname) ? appendToken(resolved) : resolved
    } catch {
      return isMediaApiPath(resolved) ? appendToken(resolved) : resolved
    }
  }

  const downloadUrl = async (path: string, downloadOptions: DownloadUrlOptions = {}): Promise<string> => {
    const method = (downloadOptions.method || 'GET').toUpperCase()
    const base = downloadOptions.apiBase || options.apiBase()
    // Strip a leading `/api` so the token is minted for the same path the
    // gateway will see (`{"method":"GET","path":"/api/backup?..."}`).
    const normalized = path.startsWith('/api/') || path === '/api' ? path.slice(4) : path
    const requestPath = normalized.startsWith('/') ? normalized : `/${normalized}`
    const data = await options.post<{ token: string; expires_at: number }>('/download-token', {
      method,
      path: `/api${requestPath}`,
    })
    const absolute = `${base}${requestPath}`
    const separator = absolute.includes('?') ? '&' : '?'
    return `${absolute}${separator}dl=${encodeURIComponent(data.token)}`
  }

  return {
    resolve,
    ensureToken,
    downloadUrl,
  }
}
