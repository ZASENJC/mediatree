import { useEffect, useState, type ReactNode } from 'react'
import { api, type MediaRoot } from '../sdk/api'
import { isLibraryOpen } from '../sdk/libraryLocks'
import { LibraryPasswordModal } from './LibraryPasswordModal'
import { LoadFailure } from './LoadFailure'

/** 上次取到的列表：再次进入页面时马上能判断，不会空一下。 */
let known: MediaRoot[] | null = null

/** 内容属于上锁的媒体库而且还没输过密码时，先要密码，再显示内容。 */
export function LibraryGate({ mediaRoot, onCancel, children }: {
  mediaRoot: string
  onCancel: () => void
  children: ReactNode
}) {
  const [libraries, setLibraries] = useState(known)
  const [error, setError] = useState<unknown>(null)
  const [attempt, setAttempt] = useState(0)
  const [, setUnlockCount] = useState(0)

  useEffect(() => {
    if (!mediaRoot) return
    let cancelled = false
    setError(null)
    api.mediaRoots().then(data => {
      known = data.items || []
      if (!cancelled) setLibraries(known)
    }, reason => { if (!cancelled) setError(reason) })
    return () => { cancelled = true }
  }, [mediaRoot, attempt])

  if (!mediaRoot) return children
  if (!libraries) return error ? <LoadFailure error={error} onRetry={() => setAttempt(value => value + 1)} /> : null
  const library = libraries.find(item => item.path === mediaRoot)
  if (!library || isLibraryOpen(library)) return children
  return <LibraryPasswordModal target={library} onOk={() => setUnlockCount(count => count + 1)} onCancel={onCancel} />
}
