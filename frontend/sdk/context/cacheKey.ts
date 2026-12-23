import { tokenFingerprint } from './sha256'
import type { ApiScope } from './types'

/**
 * Cache key from `03-contracts.md` §9:
 *
 *     serverUrl | sha256(token)[:8] | activeLibrary | featureId | contractVersion | url
 *
 * Every dimension is read **at call time**. `K-05` in `01-findings.md` is the
 * bug this fixes: the old `cache.ts` keyed only on a caller-built string, so
 * switching server or account kept serving the previous one's data.
 */
export const CACHE_KEY_SEPARATOR = ' | '

export interface CacheKeyInput {
  url: string
  /** `GET`, `POST`… Only non-GET requests are distinguished by method. */
  method?: string
  scope: ApiScope
  /** Optional extra discriminator (e.g. a JSON body hash for POST caches). */
  bodyHash?: string
}

/** The `url` component: path + query, optionally narrowed by method and body. */
export function normalizeCacheUrl(url: string, method?: string, bodyHash?: string): string {
  const upper = (method || 'GET').toUpperCase()
  let normalized = url
  // GET/HEAD keep the URL verbatim so keys stay readable and stable; other
  // verbs must not alias a GET of the same path.
  if (upper === 'GET' || upper === 'HEAD') return bodyHash ? `${normalized}#${bodyHash}` : normalized
  normalized = `${upper} ${normalized}`
  return bodyHash ? `${normalized}#${bodyHash}` : normalized
}

export function buildCacheKey(input: CacheKeyInput): string {
  const { scope } = input
  return [
    scope.serverUrl,
    scope.tokenFingerprint,
    scope.activeLibrary,
    scope.featureId,
    scope.contractVersion,
    normalizeCacheUrl(input.url, input.method, input.bodyHash),
  ].join(CACHE_KEY_SEPARATOR)
}

/**
 * Prefix shared by every key of one scope, i.e. everything except the URL part.
 * Clearing by scope prefix is what makes `session.onChange` cheap and precise.
 */
export function buildScopePrefix(scope: ApiScope): string {
  return [scope.serverUrl, scope.tokenFingerprint, scope.activeLibrary, scope.featureId, scope.contractVersion].join(
    CACHE_KEY_SEPARATOR,
  ) + CACHE_KEY_SEPARATOR
}

export function scopeFrom(partial: {
  serverUrl: string
  token: string
  activeLibrary: string
  featureId: string
  contractVersion: string
}): ApiScope {
  return {
    serverUrl: partial.serverUrl,
    tokenFingerprint: tokenFingerprint(partial.token),
    activeLibrary: partial.activeLibrary,
    featureId: partial.featureId,
    contractVersion: partial.contractVersion,
  }
}
