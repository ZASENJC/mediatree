import { useEffect, useState } from 'react'
import { api, clearCache, getToken } from '../sdk/api'
import { scanNotice } from '../sdk/scanNotice'

const POLL_MS = 2500
const DONE_VISIBLE_MS = 4500
const NOTICE_VISIBLE_MS = 15_000
const BUSY = new Set(['scanning', 'scanned', 'scraping'])

export interface ScanToastState {
  visible: boolean
  status: string
  done: number
  total: number
  notice?: string
}

const HIDDEN: ScanToastState = { visible: false, status: '', done: 0, total: 0 }

/** 轮询扫描进度：任何人触发的扫描（手动、监控、启动时）都在右下角显示。 */
export function useScanToast(): ScanToastState {
  const [toast, setToast] = useState<ScanToastState>(HIDDEN)

  useEffect(() => {
    if (!getToken()) return
    let stopped = false
    let pollTimer = 0
    let hideTimer = 0
    const scanned = new Set<string>()

    const apply = (roots: Awaited<ReturnType<typeof api.scanStatusAll>>['roots']) => {
      const active = Object.values(roots).filter(root => BUSY.has(root.status))
      if (active.length > 0) {
        for (const [path, root] of Object.entries(roots)) if (BUSY.has(root.status)) scanned.add(path)
        window.clearTimeout(hideTimer)
        const sum = (key: 'done' | 'total') => active.reduce((value, root) => value + (root[key] || 0), 0)
        const scanning = active.some(root => root.status !== 'scraping')
        setToast({
          visible: true,
          status: scanning ? '正在扫描媒体库...' : '正在刮削媒体信息...',
          done: sum('done'),
          total: sum('total'),
        })
      } else if (scanned.size > 0) {
        const notice = [...scanned]
          .map(path => [path, scanNotice(roots[path]?.cleanup_skipped)])
          .filter(([, text]) => text)
          .map(([path, text]) => `${path.split('/').filter(Boolean).pop()}：${text}`)
          .join('\n')
        scanned.clear()
        clearCache()
        setToast({ visible: true, status: '媒体库刮削完成', done: 1, total: 1, notice })
        hideTimer = window.setTimeout(() => setToast(HIDDEN), notice ? NOTICE_VISIBLE_MS : DONE_VISIBLE_MS)
      }
    }

    const poll = async () => {
      if (!document.hidden && getToken()) {
        try {
          const data = await api.scanStatusAll()
          if (!stopped) apply(data.roots || {})
        } catch {
          // 扫描服务暂时不可用时保持现状，下一轮再问。
        }
      }
      if (!stopped) pollTimer = window.setTimeout(poll, POLL_MS)
    }
    void poll()
    return () => {
      stopped = true
      window.clearTimeout(pollTimer)
      window.clearTimeout(hideTimer)
    }
  }, [])

  return toast
}
