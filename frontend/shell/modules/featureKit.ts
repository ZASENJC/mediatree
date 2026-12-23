/**
 * Small, dependency-free helpers feature packages need on top of
 * `FeatureContext` (`03-contracts.md` §9).
 *
 * Everything here exists for one reason: `04-hot-swap.md` §6.3 says a feature's
 * `dispose()` must return every counter to its pre-mount value, and the contract's
 * `lifetime` only covers timers, listeners, disposers and the `AbortSignal` —
 * **not** `requestAnimationFrame`, and not the two shell-owned storage families
 * a page needs (`scroll_*` in sessionStorage, `mediatree_excluded` /
 * `mediatree_ui_prefs` in localStorage, see `05-data-compat.md` §5).
 *
 * So:
 *
 * - {@link createFrameScheduler} creates animation frames that are cancelled by
 *   the same lifetime that created them, and counts them so a test can assert
 *   "zero pending frames after dispose";
 * - {@link readShellJson} / {@link writeShellJson} go through
 *   `ctx.storage.raw`, i.e. **no prefix**, so the eleven existing keys keep their
 *   names and their value formats (CCR-002);
 * - {@link saveScrollPosition} / {@link restoreScrollPosition} use
 *   `ctx.storage.session` with the historic `scroll_<pathname><search>` key and
 *   the historic `String(window.scrollY)` value.
 *
 * Lives under `shell/modules/` because `frontend/sdk/**` is the F2 contract
 * owner's and `frontend/components/**` belongs to F5/F6; the module has no
 * imports beyond the SDK's types so F8 can externalise it unchanged.
 */

import type { FeatureContext } from '../../sdk/context/types'

export type FrameId = number

export interface FrameScheduler {
  /** Schedules `cb` on the next animation frame; returns 0 when disposed. */
  request(cb: (timestamp: number) => void): FrameId
  cancel(id: FrameId): void
  /** Frames scheduled and not yet run; the unload check asserts 0. */
  pending(): number
  dispose(): void
}

/**
 * `requestAnimationFrame` bound to a `ctx.lifetime`.
 *
 * The contract's `FeatureLifetime` has no frame method, so frames are tracked in
 * a set here and released through `lifetime.onDispose` (which is also why
 * `stats().disposers` is non-zero while a page is mounted — that registration *is*
 * the proof that the frames are released with the package).
 */
export function createFrameScheduler(ctx: Pick<FeatureContext, 'lifetime'>): FrameScheduler {
  const lifetime = ctx.lifetime
  const view = typeof window !== 'undefined' ? window : null
  const frames = new Set<FrameId>()
  let disposed = false

  const dispose = () => {
    if (disposed) return
    disposed = true
    for (const id of frames) view?.cancelAnimationFrame(id)
    frames.clear()
  }

  lifetime.onDispose(dispose)

  return {
    request(cb) {
      if (disposed || !view) return 0
      const id = view.requestAnimationFrame(timestamp => {
        frames.delete(id)
        if (!disposed) cb(timestamp)
      })
      frames.add(id)
      return id
    },
    cancel(id) {
      if (!id) return
      frames.delete(id)
      view?.cancelAnimationFrame(id)
    },
    pending: () => frames.size,
    dispose,
  }
}

// ─── shell-level storage (05-data-compat.md §5, CCR-002) ────────────────────

/** Reads one of the shell's JSON-valued keys without adding a feature prefix. */
export function readShellJson<T>(ctx: Pick<FeatureContext, 'storage'>, key: Parameters<FeatureContext['storage']['raw']['get']>[0]): T | null {
  try {
    const raw = ctx.storage.raw.get(key)
    if (!raw) return null
    return JSON.parse(raw) as T
  } catch {
    return null
  }
}

/** Writes one of the shell's JSON-valued keys, byte-identically to the old code. */
export function writeShellJson(
  ctx: Pick<FeatureContext, 'storage'>,
  key: Parameters<FeatureContext['storage']['raw']['set']>[0],
  value: unknown,
): void {
  try {
    ctx.storage.raw.set(key, JSON.stringify(value))
  } catch {
    // Storage disabled (private mode): the page keeps working, nothing persists.
  }
}

/** `scroll_<pathname><search>` — the 12th key family, **no prefix**, no renames. */
export function scrollStorageKey(pathname: string, search: string): string {
  return `scroll_${pathname}${search}`
}

/** Default key for the current document location. */
export function currentScrollStorageKey(): string {
  if (typeof window === 'undefined') return 'scroll_'
  return scrollStorageKey(window.location.pathname, window.location.search)
}

/**
 * `saveScrollPos()` from `sdk/scroll.ts`, routed through `ctx.storage.session`.
 * Same key, same value format (`String(window.scrollY)`).
 */
export function saveScrollPosition(
  ctx: Pick<FeatureContext, 'storage'>,
  key: string = currentScrollStorageKey(),
): void {
  if (typeof window === 'undefined') return
  try {
    ctx.storage.session.set(key, String(window.scrollY))
  } catch {
    // Storage disabled: restoring is best-effort by definition.
  }
}

/**
 * `restoreScrollPos()` from `sdk/scroll.ts`, but the frame that performs the
 * scroll belongs to `frames`, so a dispose between scheduling and running leaves
 * nothing behind.
 */
export function restoreScrollPosition(
  ctx: Pick<FeatureContext, 'storage'>,
  frames: FrameScheduler,
  key: string = currentScrollStorageKey(),
): boolean {
  if (typeof window === 'undefined') return false
  let raw: string | null = null
  try {
    raw = ctx.storage.session.get(key)
  } catch {
    return false
  }
  if (!raw) return false
  const y = Number.parseInt(raw, 10)
  if (!Number.isFinite(y)) return false
  frames.request(() => {
    window.scrollTo(0, y)
  })
  return true
}
