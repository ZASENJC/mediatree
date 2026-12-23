const apiCache = new Map<string, { data: unknown; timestamp: number }>()
const CACHE_TTL = 120000
let generation = 0

/**
 * 每次清缓存都会变。功能包的 `ctx.api` 缓存也按它判断是否过期，所以清一次两边都失效；
 * 清除之前发出的请求不能再把旧数据写回来。
 */
export function cacheGeneration(): number {
  return generation
}

export function getCached<T>(key: string): T | null {
  const entry = apiCache.get(key)
  if (!entry) return null
  if (Date.now() - entry.timestamp > CACHE_TTL) {
    apiCache.delete(key)
    return null
  }
  return entry.data as T
}

/** `since` 是发出请求之前的 `cacheGeneration()`。 */
export function setCache(key: string, data: unknown, since: number) {
  if (since === generation) apiCache.set(key, { data, timestamp: Date.now() })
}

export function clearCache() {
  generation += 1
  apiCache.clear()
}
