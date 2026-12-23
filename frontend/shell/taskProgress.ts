import { useState, useEffect, useCallback } from 'react'

export interface TaskProgress {
  visible: boolean
  status: string
  done: number
  total: number
}

type TaskProgressListener = (state: TaskProgress) => void
const listeners = new Set<TaskProgressListener>()
let hideTimer = 0

export function showTaskProgress(state: Partial<Omit<TaskProgress, 'visible'>> & { visible?: boolean }) {
  window.clearTimeout(hideTimer)
  listeners.forEach(fn => fn({ visible: true, status: '', done: 0, total: 0, ...state }))
}

/** 显示"完成"几秒后再隐藏；期间开始的新任务不会被上一个的定时器关掉。 */
export function finishTaskProgress(status: string) {
  showTaskProgress({ status, done: 1, total: 1 })
  hideTimer = window.setTimeout(hideTaskProgress, 3500)
}

export function hideTaskProgress() {
  window.clearTimeout(hideTimer)
  listeners.forEach(fn => fn({ visible: false, status: '', done: 0, total: 0 }))
}

export function useTaskProgressController() {
  const [state, setState] = useState<TaskProgress>({ visible: false, status: '', done: 0, total: 0 })

  const handler = useCallback((s: TaskProgress) => {
    setState(s)
  }, [])

  useEffect(() => {
    listeners.add(handler)
    return () => { listeners.delete(handler) }
  }, [handler])

  return state
}
