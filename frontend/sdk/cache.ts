const apiCache = new Map<string, { data: unknown; timestamp: number }>()
const CACHE_TTL = 120000
let generation = 0

/** 每次清缓存都会变；清除之前发出的请求不能再把旧数据写回来。 */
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

export function setCache(key: string, data: unknown) {
  apiCache.set(key, { data, timestamp: Date.now() })
}

export function clearCache(prefix?: string) {
  generation += 1
  if (prefix) {
    for (const k of apiCache.keys()) {
      if (k.startsWith(prefix)) apiCache.delete(k)
    }
  } else {
    apiCache.clear()
  }
}
