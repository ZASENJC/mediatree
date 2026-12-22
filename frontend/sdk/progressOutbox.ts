import { api } from './api/endpoints'
import { ApiError } from './api/errors'
import { getApiBase, getToken } from './api/session'

/** 保存失败的播放进度先留在本机，服务恢复后补传。每部影片只留最后一次。 */
const STORAGE_KEY = 'mediatree:player:progress_outbox'
const MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000
const MIN_RETRY_MS = 10_000
const MAX_RETRY_MS = 60_000

interface PendingProgress {
  api_base: string
  movie_id: number
  position: number
  duration?: number
  stopped?: boolean
  at: number
}

let flushing = false
let running = false
let retryTimer = 0
let retryDelay = MIN_RETRY_MS

function read(): PendingProgress[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) || '[]')
    if (!Array.isArray(parsed)) return []
    return parsed.filter((item: PendingProgress) => item?.movie_id && Date.now() - item.at < MAX_AGE_MS)
  } catch {
    return []
  }
}

function write(items: PendingProgress[]) {
  try {
    if (items.length > 0) localStorage.setItem(STORAGE_KEY, JSON.stringify(items))
    else localStorage.removeItem(STORAGE_KEY)
  } catch {
    // 本机存储不可用时，这次进度只能放弃。
  }
}

const same = (item: PendingProgress, base: string, movieId: number) =>
  item.api_base === base && item.movie_id === movieId

/** 丢掉不晚于 `sentAt` 的暂存；期间又写入的更新要留下。 */
function settle(base: string, movieId: number, sentAt: number) {
  const items = read()
  const rest = items.filter(item => !(same(item, base, movieId) && item.at <= sentAt))
  if (rest.length !== items.length) write(rest)
}

function worthRetrying(error: unknown): boolean {
  if (!(error instanceof ApiError)) return true
  return error.status >= 500 || error.status === 429 || error.status === 401
}

/** 返回 `false` 表示没有存到服务器，已经留在本机。 */
export async function saveProgress(
  movieId: number,
  position: number,
  duration?: number,
  stopped?: boolean,
  snapshot?: boolean,
): Promise<boolean> {
  const base = getApiBase()
  const at = Date.now()
  try {
    await api.saveProgress(movieId, position, duration, stopped, snapshot)
    settle(base, movieId, at)
    return true
  } catch (error) {
    if (!worthRetrying(error)) return true
    const rest = read().filter(item => !same(item, base, movieId))
    write([...rest, { api_base: base, movie_id: movieId, position, duration, stopped, at }])
    scheduleFlush()
    return false
  }
}

/** 别的设备可能已经看得更远或看完了，这时不能用旧进度覆盖。 */
async function resend(item: PendingProgress): Promise<void> {
  const current = await api.getProgress(item.movie_id)
  const ahead = current.position >= item.position || (current.played && !current.position)
  if (!ahead) await api.saveProgress(item.movie_id, item.position, item.duration, item.stopped)
}

export async function flushProgress(): Promise<void> {
  if (flushing || !getToken()) return
  const base = getApiBase()
  const items = read().filter(item => item.api_base === base)
  if (items.length === 0) return
  flushing = true
  try {
    for (const item of items) {
      try {
        await resend(item)
      } catch (error) {
        if (worthRetrying(error)) throw error
      }
      settle(base, item.movie_id, item.at)
    }
    retryDelay = MIN_RETRY_MS
  } catch {
    retryDelay = Math.min(MAX_RETRY_MS, retryDelay * 2)
    scheduleFlush()
  } finally {
    flushing = false
  }
}

function scheduleFlush() {
  if (!running) return
  window.clearTimeout(retryTimer)
  retryTimer = window.setTimeout(() => void flushProgress(), retryDelay)
}

function flushNow() {
  retryDelay = MIN_RETRY_MS
  void flushProgress()
}

/** 应用壳在登录后调用；返回停止函数。 */
export function startProgressOutbox(): () => void {
  running = true
  window.addEventListener('online', flushNow)
  flushNow()
  return () => {
    running = false
    window.removeEventListener('online', flushNow)
    window.clearTimeout(retryTimer)
  }
}
