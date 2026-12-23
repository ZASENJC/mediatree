import type { SessionService } from './types'

/**
 * Pure, dependency-free session double. Used by the SDK unit tests and by the
 * shell when it wants a detached context (F3). The real service — which reads
 * the shell singletons — is `sessionBridge.ts`, kept separate so importing the
 * types never pulls in `@capacitor/core`.
 */
export interface MutableSession extends SessionService {
  setToken(token: string): void
  setActiveLibrary(library: string): void
  setServerUrl(url: string): void
  /** Fire `onChange` without changing a value (the "logout" / refresh case). */
  notifyChange(): void
  /** Live subscribers; lets tests assert the shell did not leak one. */
  listenerCount(): number
}

export function createMutableSession(initial: {
  token?: string
  activeLibrary?: string
  serverUrl?: string
} = {}): MutableSession {
  let token = initial.token ?? ''
  let activeLibrary = initial.activeLibrary ?? ''
  let serverUrl = initial.serverUrl ?? ''
  const handlers = new Set<() => void>()
  const notify = () => handlers.forEach(handler => handler())

  return {
    token: () => token,
    activeLibrary: () => activeLibrary,
    serverUrl: () => serverUrl,
    onChange(cb) {
      handlers.add(cb)
      return () => handlers.delete(cb)
    },
    setToken(value) {
      token = value
      notify()
    },
    setActiveLibrary(value) {
      activeLibrary = value
      notify()
    },
    setServerUrl(value) {
      serverUrl = value
      notify()
    },
    notifyChange: notify,
    listenerCount: () => handlers.size,
  }
}
