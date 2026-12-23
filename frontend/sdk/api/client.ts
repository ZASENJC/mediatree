import { cacheGeneration, getCached, setCache, clearCache } from '../cache'
import { setDatabaseDamaged } from '../databaseDamage'
import { apiErrorFrom } from './errors'
import { clearActiveLibrary, getApiBase, getToken, sessionExpired, setToken } from './session'

export interface RequestOptions extends RequestInit {
  /** 401 不当作登录过期：用于登录本身，以及旧后端可能没有的接口。 */
  keepSession?: boolean
  /** 不是 GET 但没有改媒体库的内容（搜索、换令牌、保存进度），不清缓存。 */
  keepCache?: boolean
}

export function authHeaders(): Record<string, string> {
  const token = getToken()
  return token ? { Authorization: `Bearer ${token}` } : {}
}

/** 同一份缓存数据正在取时共用一个请求：一页上百张卡片会同时要刮削器列表。 */
const inflight = new Map<string, Promise<unknown>>()

function cachedRequest<T>(url: string, options: RequestOptions, cacheKey: string): Promise<T> {
  const cached = getCached<T>(cacheKey)
  if (cached !== null) return Promise.resolve(cached)
  const generation = cacheGeneration()
  const flightKey = `${generation}|${cacheKey}`
  const pending = inflight.get(flightKey)
  if (pending) return pending as Promise<T>
  const flight = request<T>(url, options)
    .then(data => {
      setCache(cacheKey, data, generation)
      return data
    })
    .finally(() => inflight.delete(flightKey))
  inflight.set(flightKey, flight)
  return flight
}

/** 改数据的请求结束后（失败也算，可能已经改了一部分）自动清掉全部缓存，调用处不用再清。 */
export async function request<T>(url: string, options: RequestOptions = {}, cacheKey?: string): Promise<T> {
  if (cacheKey) return cachedRequest<T>(url, options, cacheKey)
  const { keepSession, keepCache, headers, ...init } = options
  const sent = getToken()
  const res = await fetch(`${getApiBase()}${url}`, {
    ...init,
    headers: { ...(headers as Record<string, string> | undefined), ...authHeaders() },
    cache: 'no-store',
  }).finally(() => {
    if (init.method && init.method !== 'GET' && !keepCache) clearCache()
  })
  if (!res.ok) {
    if (res.status === 401 && !keepSession && sessionExpired(sent)) {
      setToken('')
      clearActiveLibrary()
      if (window.location.pathname !== '/login') {
        window.location.href = '/login'
      }
    }
    const error = await apiErrorFrom(res)
    if (error.code === 'database_damaged') setDatabaseDamaged(true)
    throw error
  }
  return res.json()
}

export { clearCache }
