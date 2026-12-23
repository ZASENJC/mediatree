import { cacheGeneration } from '../cache'
import type { ApiScope } from './types'
import { buildScopePrefix } from './cacheKey'

export interface CacheEntry<T = unknown> {
  data: T
  timestamp: number
  generation: number
  tags: string[]
}

export interface ApiCacheOptions {
  /** Same TTL the pre-SDK `cache.ts` used (120 s). */
  ttlMs?: number
  now?: () => number
}

const DEFAULT_TTL_MS = 120_000

/**
 * Scope-aware cache + single-flight registry.
 *
 * Two rules from `03-contracts.md` §9 live here:
 * - same key ⇒ the second caller joins the pending promise instead of issuing a
 *   second request;
 * - invalidation is by tag (`movies:<media_root>`) or wholesale (session
 *   change), never by "whatever the caller felt like prefixing".
 *
 * `get` reports a miss explicitly instead of returning `null`: the old
 * `cache.ts` returned `null` for both "miss" and "cached null", so a cached
 * `null` was re-fetched forever (K-05 adjacent bug). `CacheLookup` removes that
 * ambiguity.
 */
export type CacheLookup<T> = { hit: true; value: T } | { hit: false }

export class ScopedApiCache {
  private readonly entries = new Map<string, CacheEntry>()
  private readonly inflight = new Map<string, Promise<unknown>>()
  private readonly byTag = new Map<string, Set<string>>()
  private readonly ttlMs: number
  private readonly now: () => number

  constructor(options: ApiCacheOptions = {}) {
    this.ttlMs = options.ttlMs ?? DEFAULT_TTL_MS
    this.now = options.now ?? (() => Date.now())
  }

  get<T>(key: string): CacheLookup<T> {
    const entry = this.entries.get(key)
    if (!entry) return { hit: false }
    if (entry.generation !== cacheGeneration() || this.now() - entry.timestamp > this.ttlMs) {
      this.delete(key)
      return { hit: false }
    }
    return { hit: true, value: entry.data as T }
  }

  /** `since` 是发出请求之前的 `cacheGeneration()`；之后清过缓存就不再写入。 */
  set<T>(key: string, data: T, tags: string[] = [], since = cacheGeneration()): void {
    if (since !== cacheGeneration()) return
    this.delete(key)
    this.entries.set(key, { data, timestamp: this.now(), generation: since, tags: [...tags] })
    for (const tag of tags) {
      let keys = this.byTag.get(tag)
      if (!keys) {
        keys = new Set()
        this.byTag.set(tag, keys)
      }
      keys.add(key)
    }
  }

  delete(key: string): boolean {
    const entry = this.entries.get(key)
    if (!entry) return false
    for (const tag of entry.tags) {
      const keys = this.byTag.get(tag)
      if (!keys) continue
      keys.delete(key)
      if (keys.size === 0) this.byTag.delete(tag)
    }
    return this.entries.delete(key)
  }

  /** Drop every cached entry carrying any of `tags`. */
  invalidate(tags: string | string[]): number {
    const list = Array.isArray(tags) ? tags : [tags]
    const doomed = new Set<string>()
    for (const tag of list) {
      const keys = this.byTag.get(tag)
      if (!keys) continue
      for (const key of keys) doomed.add(key)
      this.byTag.delete(tag)
    }
    for (const key of doomed) this.delete(key)
    return doomed.size
  }

  /** Drop every entry belonging to one scope (session change). */
  clearScope(scope: ApiScope): number {
    const prefix = buildScopePrefix(scope)
    const doomed = [...this.entries.keys()].filter(key => key.startsWith(prefix))
    // A session change can also leave entries of the *previous* scope behind,
    // which is the whole point of the "整体清空缓存" rule; the caller passes
    // `clear()` for that. `clearScope` exists for targeted tests / tooling.
    for (const key of doomed) this.delete(key)
    return doomed.length
  }

  clear(): void {
    this.entries.clear()
    this.byTag.clear()
  }

  /**
   * Run `fn` once per key while another call is in flight, and hand the same
   * promise to every caller.
   */
  singleFlight<T>(key: string, fn: () => Promise<T>): Promise<T> {
    const pending = this.inflight.get(key)
    if (pending) return pending as Promise<T>
    let promise: Promise<T>
    try {
      promise = fn()
    } catch (error) {
      return Promise.reject(error)
    }
    const tracked = promise.finally(() => {
      // Only drop the entry if it is still ours: a nested single-flight with the
      // same key would otherwise remove the newer registration.
      if (this.inflight.get(key) === tracked) this.inflight.delete(key)
    })
    this.inflight.set(key, tracked)
    return tracked
  }

  stats(): { cached: number; inflight: number; tags: number } {
    return { cached: this.entries.size, inflight: this.inflight.size, tags: this.byTag.size }
  }

  /** Only for tests / diagnostics. */
  keys(): string[] {
    return [...this.entries.keys()]
  }
}
