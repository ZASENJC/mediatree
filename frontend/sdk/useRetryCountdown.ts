import { useEffect, useRef, useState } from 'react'

/** 被限速后的剩余秒数。到时间调用 `onElapsed`，好把已经过时的提示收起来。 */
export function useRetryCountdown(onElapsed: () => void): [number, (seconds: number) => void] {
  const [seconds, setSeconds] = useState(0)
  const deadline = useRef(0)
  const elapsed = useRef(onElapsed)
  elapsed.current = onElapsed

  useEffect(() => {
    if (seconds <= 0) return
    // 后台标签页的定时器会被放慢，所以按截止时间算，不逐秒递减。
    const timer = window.setTimeout(() => {
      const left = Math.max(0, Math.ceil((deadline.current - Date.now()) / 1000))
      setSeconds(left)
      if (left === 0) elapsed.current()
    }, 1000)
    return () => window.clearTimeout(timer)
  }, [seconds])

  return [seconds, (next: number) => {
    deadline.current = Date.now() + next * 1000
    setSeconds(next)
  }]
}
