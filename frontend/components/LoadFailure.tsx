import { useEffect, useRef } from 'react'
import { ApiError, errorText, isUnavailable } from '../sdk/api/errors'

const AUTO_RETRY_MS = 8000

/** 加载失败的占位：说明原因并可重试；服务暂停或断网时自动再试。 */
export function LoadFailure({ error, onRetry, title = '加载失败' }: {
  error: unknown
  onRetry: () => void
  title?: string
}) {
  const temporary = isUnavailable(error) || !(error instanceof ApiError)
  const retryRef = useRef(onRetry)
  retryRef.current = onRetry

  useEffect(() => {
    if (!temporary) return
    const timer = window.setTimeout(() => retryRef.current(), AUTO_RETRY_MS)
    return () => window.clearTimeout(timer)
  }, [error, temporary])

  return (
    <div className="glass-panel px-6 py-16 text-center" role="alert">
      <p className="text-base font-medium text-white">{temporary ? '暂时无法加载' : title}</p>
      <p className="mt-2 text-sm text-gray-400">{errorText(error)}</p>
      {temporary && <p className="mt-1 text-xs text-gray-500">恢复后会自动刷新</p>}
      <button type="button" onClick={onRetry} className="glass-button mt-4 px-4 py-2 text-sm">重试</button>
    </div>
  )
}
