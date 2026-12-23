import { useEffect, useRef } from 'react'

function scrollKey(): string {
  return `scroll_${window.location.pathname}${window.location.search}`
}

export function saveScrollPos() {
  try {
    sessionStorage.setItem(scrollKey(), String(window.scrollY))
  } catch {}
}

export function restoreScrollPos() {
  try {
    const y = sessionStorage.getItem(scrollKey())
    if (y) {
      requestAnimationFrame(() => window.scrollTo(0, parseInt(y, 10)))
    }
  } catch {}
}

/** 内容出来之前页面不够高，滚不到原来的位置，所以等 `ready` 后再恢复，只做一次。 */
export function useRestoreScroll(ready: boolean, restore: () => void = restoreScrollPos) {
  const done = useRef(false)
  useEffect(() => {
    if (!ready || done.current) return
    done.current = true
    restore()
  })
}
