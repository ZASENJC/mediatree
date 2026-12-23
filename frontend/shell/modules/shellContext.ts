/**
 * Builds a `FeatureContext` for each mount, from the SDK plus the shell's
 * services (S1 / S5 / S6 / S8 in `specs/frontend-inventory.md` §2).
 *
 * The SDK owns the contract shape (`frontend/sdk/context`); F3 owns the *wiring*:
 * who provides `session`, `navigation`, `ui`, `theme` and `host`. Everything here
 * reads the live session on each call, so switching server / account / library
 * cannot leave a feature holding another scope's data (`03 §9`).
 */

import {
  createFeatureContext,
  createSessionService,
  createLifetime,
  type FeatureContext,
  type FeatureHostAdapter,
  type FeatureLifetime,
  type NavigationAdapter,
  type ThemeTokens,
  type ToastInput,
  type UiService,
} from '../../sdk/context'
import type { TaskProgressState } from '../../sdk/context/types'
import { registerSessionResetHandler, sessionExpired, setToken } from '../../sdk/api/session'
import type { ShellHistory } from './history'
import { showToast } from '../toast'
import { hideTaskProgress, showTaskProgress } from '../taskProgress'

export interface ShellContextServices {
  shellVersion: string
  contractVersion: string
  history: ShellHistory
  host: FeatureHostAdapter
  /** Live `--mt-*` tokens; re-read on every call so a theme change is visible. */
  themeTokens(): ThemeTokens
  /** Fires when the active theme changes. */
  onThemeChange?(cb: () => void): () => void
}

/**
 * `ctx.ui`: the shell's toast / task-progress singletons, which are exactly what
 * `showToast()` / `showTaskProgress()` already drive, so a migrated feature keeps
 * the same visual behaviour without importing the shell module.
 */
export function createShellUiService(): UiService {
  return {
    toast(message: ToastInput) {
      showToast(typeof message === 'string' ? message : message.message)
    },
    async confirm(message: string) {
      if (typeof globalThis.confirm === 'function') return globalThis.confirm(message)
      return false
    },
    openModal() {
      // F5 (`features/settings`) owns the modal surfaces; until then a feature that
      // asks for one gets a handle it can close rather than a fake dialog.
      let close: () => void = () => {}
      const closed = new Promise<void>(resolve => {
        close = resolve
      })
      return { close, closed }
    },
    taskProgress: {
      show(state: Partial<TaskProgressState> & { visible?: boolean }) {
        showTaskProgress(state)
      },
      hide() {
        hideTaskProgress()
      },
      update(state: Partial<TaskProgressState>) {
        showTaskProgress(state)
      },
    },
  }
}

/** `ctx.navigation` over the shell's single history (CCR-001). */
export function createShellNavigationAdapter(history: ShellHistory): NavigationAdapter {
  return {
    navigate(to, options) {
      if (options?.replace) history.replace(to, options.state)
      else history.push(to, options?.state)
    },
    current: () => ({
      pathname: history.location.pathname,
      search: history.location.search,
      state: history.location.state,
    }),
    subscribe(cb) {
      // `history.listen` fires for `state`-only changes too, which is what the
      // settings drawer relies on (`CCR-001`).
      return history.listen(update => {
        cb({
          pathname: update.location.pathname,
          search: update.location.search,
          state: update.location.state,
        })
      })
    },
  }
}

export interface CreateShellContextOptions extends ShellContextServices {
  featureId: string
  /** Overrides the lifetime (the runtime creates one per mount). */
  lifetime?: FeatureLifetime
}

/**
 * One context per mount. A swap gets a **fresh** lifetime: the old one is aborted
 * by the old feature's `dispose()`, so reusing it would hand the new version a
 * dead `AbortSignal` and every request would cancel immediately.
 */
export function createShellFeatureContext(options: CreateShellContextOptions): FeatureContext {
  return createFeatureContext({
    featureId: options.featureId,
    contractVersion: options.contractVersion,
    lifetime: options.lifetime ?? createLifetime(options.featureId),
    navigation: createShellNavigationAdapter(options.history),
    session: createSessionService(),
    ui: createShellUiService(),
    theme: {
      tokens: options.themeTokens,
      onChange: cb => options.onThemeChange?.(cb) ?? (() => {}),
    },
    host: options.host,
    onUnauthorized(sentToken) {
      // A 401 means the session is gone: drop the token so the shell falls back to
      // the login screen instead of leaving every feature retrying. The SDK's own
      // cache clear is triggered by `registerSessionResetHandler` inside
      // `setToken`/`session.onChange`, which every mounted context subscribes to.
      if (sessionExpired(sentToken)) setToken('')
    },
  })
}

/** Reads the live theme tokens off `:root`, matching what `theme.ts` applies. */
export function readThemeTokens(doc: Document = document): ThemeTokens {
  const tokens: ThemeTokens = {}
  const style = getComputedStyle(doc.documentElement)
  for (let i = 0; i < style.length; i += 1) {
    const name = style[i]
    if (name && name.startsWith('--mt-')) tokens[name] = style.getPropertyValue(name).trim()
  }
  return tokens
}

/**
 * Theme change signal. `sdk/theme.ts` (owned by the contract owner) applies tokens
 * by writing inline properties on `:root`, and the settings page calls it
 * directly, so the shell watches the DOM instead of intercepting the call.
 */
export function subscribeThemeChanges(cb: () => void, doc: Document = document): () => void {
  let observer: MutationObserver | null = null
  if (typeof MutationObserver !== 'undefined') {
    observer = new MutationObserver(cb)
    observer.observe(doc.documentElement, {
      attributes: true,
      attributeFilter: ['style', 'data-mediatree-theme', 'data-mediatree-color-scheme'],
    })
  }
  const onStorage = (event: StorageEvent) => {
    if (!event.key || event.key === 'mediatree_active_theme') cb()
  }
  window.addEventListener('storage', onStorage)
  return () => {
    observer?.disconnect()
    window.removeEventListener('storage', onStorage)
  }
}
