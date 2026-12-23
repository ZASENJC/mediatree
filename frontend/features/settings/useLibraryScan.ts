import { useCallback, useEffect, useRef, useState } from 'react'
import { api, clearCache } from '../../sdk/api'
import { scanNotice } from '../../sdk/scanNotice'
import { ApiError, errorText, isUnavailable } from '../../sdk/api/errors'

const POLL_MS = 2000
const LOG_LINES = 80
/** 扫描请求已返回但一直看不到"进行中"时，等这么久就当作已经结束。 */
const SETTLE_MS = 5000
const BUSY = new Set(['scanning', 'scanned', 'scraping'])

export interface LibraryScan {
  phase: 'clearing' | 'running' | 'finished' | 'failed'
  /** 后端报告的状态：`done`、`cancelled`、`disabled` 等。 */
  status: string
  done: number
  total: number
  message: string
  /** 找不到文件的影片没有清理时的说明。 */
  notice: string
  lines: string[]
}

interface Tracking {
  seenBusy: boolean
  settledAt: number
}

/** 网关超时或断线不代表扫描失败：旧后端会一直占着请求直到扫描结束。 */
function scanRejected(error: unknown): boolean {
  return error instanceof ApiError && (error.status < 500 || isUnavailable(error))
}

export function useLibraryScan() {
  const [scans, setScans] = useState<Record<string, LibraryScan>>({})
  const tracked = useRef(new Map<string, Tracking>())
  const timer = useRef(0)
  const alive = useRef(false)

  const patch = useCallback((root: string, next: Partial<LibraryScan>) => {
    if (!alive.current) return
    setScans(prev => ({
      ...prev,
      [root]: { ...(prev[root] ?? { phase: 'running', status: '', done: 0, total: 0, message: '', notice: '', lines: [] }), ...next },
    }))
  }, [])

  const poll = useCallback(async () => {
    window.clearTimeout(timer.current)
    try {
      const { roots } = await api.scanStatusAll()
      if (!alive.current) return
      for (const [root, state] of Object.entries(roots || {})) {
        if (BUSY.has(state.status) && !tracked.current.has(root)) {
          tracked.current.set(root, { seenBusy: true, settledAt: Date.now() })
        }
      }
      for (const [root, tracking] of [...tracked.current]) {
        const state = roots?.[root]
        const busy = Boolean(state && BUSY.has(state.status))
        if (busy) tracking.seenBusy = true
        // 刚触发时读到的可能还是上一次的"done"，要等看到进行中或请求返回一会儿之后才算数。
        const settled = tracking.settledAt > 0 && Date.now() - tracking.settledAt > SETTLE_MS
        const finished = !busy && (tracking.seenBusy || settled)
        const log = await api.scanLog(root, LOG_LINES).catch(() => null)
        patch(root, {
          phase: finished ? 'finished' : 'running',
          status: state?.status ?? '',
          ...(busy || finished ? { done: state?.done ?? 0, total: state?.total ?? 0 } : {}),
          ...(log ? { lines: log.lines } : {}),
          ...(finished && state?.cleanup_skipped ? { notice: scanNotice(state.cleanup_skipped) } : {}),
        })
        if (finished) {
          tracked.current.delete(root)
          clearCache()
        }
      }
    } catch {
      // 状态接口暂时不可用时保持现状，下一轮再问。
    }
    if (alive.current && tracked.current.size > 0) {
      window.clearTimeout(timer.current)
      timer.current = window.setTimeout(poll, POLL_MS)
    }
  }, [patch])

  useEffect(() => {
    alive.current = true
    // 打开设置时若已有扫描在跑，直接接着显示进度。
    void poll()
    return () => {
      alive.current = false
      window.clearTimeout(timer.current)
      tracked.current.clear()
    }
  }, [poll])

  const start = useCallback(async (root: string) => {
    const fail = (error: unknown) => {
      tracked.current.delete(root)
      patch(root, { phase: 'failed', message: errorText(error, '扫描失败') })
    }
    clearCache()
    patch(root, { phase: 'clearing', status: '', done: 0, total: 0, message: '', notice: '', lines: [] })
    try {
      await api.clearLibrary(root)
    } catch (error) {
      fail(error)
      return
    }
    if (!alive.current) return
    const tracking: Tracking = { seenBusy: false, settledAt: 0 }
    tracked.current.set(root, tracking)
    patch(root, { phase: 'running' })
    api.scan(root).then(result => {
      // 旧后端只在这里说明，状态接口里没有。
      const notice = scanNotice(result.roots?.find(item => item.media_root === root)?.cleanup_skipped)
      if (notice) patch(root, { notice })
    }).catch(error => {
      if (scanRejected(error)) fail(error)
    }).finally(() => { tracking.settledAt = Date.now() })
    timer.current = window.setTimeout(poll, POLL_MS)
  }, [patch, poll])

  return { scans, start }
}
