/**
 * Browse feature package — the per-mount runtime.
 *
 * The page's mutable, non-React state, all of it tied to the mount:
 *
 * | What | Old home | Now |
 * |---|---|---|
 * | mobile tree close timer | `window.setTimeout` in a ref (B11 §4.1) | `runtime.timers` (`ctx.lifetime`) |
 * | opening animation timer | `window.setTimeout` | `runtime.timers` |
 * | movie list reads | `api.movies()` + `getCached` | `runtime.track` + `ctx.api` |
 * | excluded folders | `getExcluded()` / `setExcluded()` (module localStorage) | `ctx.storage.raw` (`mediatree_excluded`, §5) |
 * | scroll position | `saveScrollPos()` (module sessionStorage) | `ctx.storage.session` (`scroll_*`, §5) |
 *
 * `track()` is the read-race guard: the browse list reloads on every page / sort /
 * filter change, and the old code had no protection against a slow page-0 response
 * landing after a fast page-1 response.
 */

import type { FeatureContext } from '../../sdk/context/types'
import type { Movie } from '../../sdk/api/types'
import {
  createFrameScheduler,
  readShellJson,
  restoreScrollPosition,
  saveScrollPosition,
  writeShellJson,
  type FrameScheduler,
} from '../../shell/modules/featureKit'
import { createGridMotionController, type GridMotionController } from '../../shell/modules/gridMotion'
import { createBrowseApi, type BrowseApi, type BrowseMovieParams } from './browseApi'

/** Carried across a hot swap (`04 §6.2`). */
export interface BrowseSnapshot {
  /** `window.scrollY` when the snapshot was taken. */
  scrollY: number
  /** The sessionStorage key it belongs to (`scroll_<pathname><search>`). */
  scrollKey: string
  /** Current sort, mirrored from the URL so a swap restores the ordering. */
  sort: string
  /** Last search keyword (the `code` filter). */
  searchQuery: string
  /** Selected folder path, and which page of the list was open. */
  folder: string
  page: number
}

export interface SnapshotInputs {
  sort: string
  searchQuery: string
  folder: string
  page: number
}

export interface BrowseRuntime {
  readonly ctx: FeatureContext
  readonly api: BrowseApi
  readonly frames: FrameScheduler
  readonly motion: GridMotionController
  readonly timers: {
    setTimeout(handler: () => void, ms: number): ReturnType<typeof setTimeout>
    clearTimeout(id: ReturnType<typeof setTimeout> | undefined): void
  }
  readonly restored: BrowseSnapshot | null
  publishSnapshotInputs(next: SnapshotInputs): void
  snapshot(): BrowseSnapshot
  /**
   * Reads one page of the movie list under a generation guard: a newer request for
   * the same name wins, an aborted one rejects with `AbortError`.
   */
  loadMovies(params: BrowseMovieParams, name?: string): Promise<{ movies: Movie[]; total: number }>
  /** Pages already fetched, keyed like the old `movies_<params>` cache key. */
  cacheKeyFor(params: BrowseMovieParams): string
  /** `mediatree_excluded` (`05 §5`), read and written through `storage.raw`. */
  excluded(): Set<string>
  setExcluded(next: Set<string>): void
  saveScroll(): void
  restoreScroll(): void
  /** `true` once `dispose()` ran; see the home runtime's note. */
  readonly disposed: boolean
  pendingFrames(): number
  dispose(): void
}

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === 'AbortError'
}

export function createBrowseRuntime(
  ctx: FeatureContext,
  container: HTMLElement,
  restored: BrowseSnapshot | null = null,
): BrowseRuntime {
  const frames = createFrameScheduler(ctx)
  const api = createBrowseApi(ctx)
  const motion = createGridMotionController({ lifetime: ctx.lifetime, root: container })

  const tasks = new Map<string, AbortController>()
  const generations = new Map<string, number>()
  let disposed = false
  let inputs: SnapshotInputs = restored
    ? {
        sort: restored.sort,
        searchQuery: restored.searchQuery,
        folder: restored.folder,
        page: restored.page,
      }
    : { sort: 'created_desc', searchQuery: '', folder: '', page: 0 }

  const runtime: BrowseRuntime = {
    ctx,
    api,
    frames,
    motion,
    restored,
    timers: {
      setTimeout: (handler, ms) => ctx.lifetime.setTimeout(handler, ms),
      clearTimeout: id => {
        if (id !== undefined) ctx.lifetime.clearTimeout(id)
      },
    },
    publishSnapshotInputs(next) {
      inputs = next
    },
    snapshot() {
      const scroll = readCurrentScroll()
      return {
        scrollY: scroll.scrollY,
        scrollKey: scroll.scrollKey,
        sort: inputs.sort,
        searchQuery: inputs.searchQuery,
        folder: inputs.folder,
        page: inputs.page,
      }
    },
    loadMovies(params, name = 'movies') {
      if (disposed) return Promise.reject(new DOMException('disposed', 'AbortError'))
      const previous = tasks.get(name)
      previous?.abort(new DOMException('superseded', 'AbortError'))
      const generation = (generations.get(name) ?? 0) + 1
      generations.set(name, generation)
      const controller = new AbortController()
      tasks.set(name, controller)
      // 被取代的旧请求收尾时，不能删掉新请求的控制器。
      const forget = () => {
        if (tasks.get(name) === controller) tasks.delete(name)
      }
      return api.movies(params, controller.signal).then(
        data => {
          forget()
          if (disposed || generations.get(name) !== generation) {
            throw new DOMException('superseded', 'AbortError')
          }
          return data
        },
        error => {
          forget()
          throw error
        },
      )
    },
    cacheKeyFor(params) {
      // The old page's key, kept recognisable in logs even though the real cache
      // now lives inside `ctx.api` (scope-aware, TTL 120 s).
      return `movies_${JSON.stringify(params)}`
    },
    excluded() {
      const raw = readShellJson<string[]>(ctx, 'mediatree_excluded')
      return new Set(Array.isArray(raw) ? raw.filter(item => typeof item === 'string') : [])
    },
    setExcluded(next) {
      // Byte-identical to `store.ts:setExcluded` — a JSON array of strings, key
      // `mediatree_excluded`, **no** feature prefix (CCR-002).
      writeShellJson(ctx, 'mediatree_excluded', [...next])
    },
    saveScroll() {
      saveScrollPosition(ctx)
    },
    restoreScroll() {
      restoreScrollPosition(ctx, frames)
    },
    get disposed() {
      return disposed
    },
    pendingFrames: () => frames.pending() + motion.pendingFrames(),
    dispose() {
      if (disposed) return
      disposed = true
      for (const controller of tasks.values()) controller.abort(new DOMException('disposed', 'AbortError'))
      tasks.clear()
      motion.dispose()
      frames.dispose()
    },
  }

  if (restored) {
    const y = restored.scrollY
    if (y > 0 && typeof window !== 'undefined') {
      frames.request(() => window.scrollTo(0, y))
    } else if (restored.scrollKey) {
      restoreScrollPosition(ctx, frames, restored.scrollKey)
    }
  }

  return runtime
}

function readCurrentScroll(): { scrollY: number; scrollKey: string } {
  if (typeof window === 'undefined') return { scrollY: 0, scrollKey: '' }
  return {
    scrollY: Math.max(0, Math.round(window.scrollY || 0)),
    scrollKey: `scroll_${window.location.pathname}${window.location.search}`,
  }
}

export { isAbortError }
