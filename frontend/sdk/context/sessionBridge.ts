import { getActiveLibrary, getServerUrl, getToken, registerSessionResetHandler } from '../api/session'
import type { SessionService, Unsubscribe } from './types'

/**
 * `ctx.session` — read-only view over the shell-owned session singletons (S1)
 * plus a change subscription (S2, previously `registerSessionResetHandler`).
 *
 * Values are read lazily on every call, never captured at construction: a
 * feature mounted before login must see the token appear, and a feature mounted
 * on server A must not keep using A after the user switches to B.
 *
 * This lives apart from `session.ts` so that importing the SDK types (or the
 * pure `MutableSession` test double) does not drag in `@capacitor/core`.
 */
export function createSessionService(): SessionService {
  return {
    token: () => getToken(),
    activeLibrary: () => getActiveLibrary(),
    serverUrl: () => getServerUrl(),
    onChange(cb: () => void): Unsubscribe {
      return registerSessionResetHandler(cb)
    },
  }
}
