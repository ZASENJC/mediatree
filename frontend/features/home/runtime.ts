/**
 * Home feature package — the per-mount runtime.
 *
 * `04-hot-swap.md` §6.3 requires `dispose()` to return every counter to its
 * pre-mount value, and `03-contracts.md` §9 requires everything a package creates
 * to be released with the package. React state alone cannot do that, because the
 * page owns things that outlive a render but must die with the mount:
 *
 * | What | Why it cannot be plain React | Where it goes |
 * |---|---|---|
 * | debounce / animation timers | counted by `lifetime.stats()` | `ctx.lifetime.setTimeout` |
 * | animation frames | **not** covered by `lifetime` | {@link createFrameScheduler} |
 * | grid FLIP motion | 16 `requestAnimationFrame` sites (B11 §4.1) | `gridMotion.ts` controller |
 * | in-flight reads | must be aborted on dispose | `track()` + `AbortSignal` |
 * | scroll position | `scroll_*` in sessionStorage (§5) | `ctx.storage.session` |
 * | grid order / prefs | `mediatree_excluded`, `mediatree_ui_prefs` (§5) | `ctx.storage.raw` |
 *
 * `track()` doubles as the page's race guard: each named task keeps a generation
 * counter and its own `AbortController`, so a slow response for an older input can
 * never overwrite a newer one — the defect class B11 §10 OBS-1 describes, fixed
 * here rather than postponed.
 */

import type { FeatureContext } from '../../sdk/context/types'
import type { FolderNode, ScrapeSearchResult } from '../../sdk/api/types'
import {
  createFrameScheduler,
  readShellJson,
  restoreScrollPosition,
  saveScrollPosition,
  writeShellJson,
  type FrameScheduler,
} from '../../shell/modules/featureKit'
import { createGridMotionController, type GridMotionController } from '../../shell/modules/gridMotion'
import { createHomeApi, type HomeApi } from './homeApi'

export type HomeSort =
  | 'name'
  | 'created_desc'
  | 'created_asc'
  | 'release_date_desc'
  | 'release_date_asc'
  | 'random'

/** Carried across a hot swap (`04 §6.2`: `snapshot()` → `dispose()` → `mount(snapshot)`). */
export interface HomeSnapshot {
  /** `window.scrollY` when the snapshot was taken. */
  scrollY: number
  /** The sessionStorage key it belongs to (`scroll_<pathname><search>`, §5). */
  scrollKey: string
  /** Current sort, so the new version opens on the same ordering. */
  sort: HomeSort
  /** Last keyword typed into the folder-scrape search box. */
  searchQuery: string
  /** Folder whose context menu was open, if any. */
  activeFolderPath: string
  activeMediaRoot: string
}

export interface SnapshotInputs {
  sort: HomeSort
  searchQuery: string
  activeFolderPath: string
  activeMediaRoot: string
}

export interface UiPrefsLike {
  hideHomeTitleText?: boolean
  showSourceName?: boolean
}

export interface HomeRuntime {
  readonly ctx: FeatureContext
  readonly api: HomeApi
  readonly frames: FrameScheduler
  /** `ctx.lifetime`'s timer pair, so no call site reaches for the globals. */
  readonly timers: {
    setTimeout(handler: () => void, ms: number): ReturnType<typeof setTimeout>
    clearTimeout(id: ReturnType<typeof setTimeout> | undefined): void
  }
  /** Lifetime-scoped FLIP motion for this mount's grids (`04 §6.3`). */
  readonly motion: GridMotionController
  /** The snapshot handed back by `mount`, when this mount is a swap. */
  readonly restored: HomeSnapshot | null
  /** Records what `snapshot()` has to include; cheap, called after each change. */
  publishSnapshotInputs(next: SnapshotInputs): void
  /** Builds the snapshot from the live (still mounted) instance. */
  snapshot(): HomeSnapshot
  /**
   * Runs `task` under a per-name generation guard and its own `AbortSignal`. A
   * newer call with the same name aborts the previous one and consumes its
   * result; `dispose()` aborts every live task.
   */
  track<T>(name: string, task: (signal: AbortSignal) => Promise<T>): Promise<T>
  /** Scrape search with the OBS-1 race fix (abort + last-write-wins). */
  searchScrape(query: string, scraper: string, mediaRoot: string): Promise<ScrapeSearchResult[]>
  /** `mediatree_excluded` (`05 §5`), read through `storage.raw`. */
  excluded(): Set<string>
  /** `mediatree_ui_prefs` (`05 §5`). */
  uiPrefs(): UiPrefsLike
  /** Drops this feature's cached reads (the old `clearCache()` after a mutation). */
  clearCache(): void
  /** Home's own folder ordering (name / created / release date / random). */
  sortFolders(nodes: FolderNode[], sort: HomeSort): FolderNode[]
  saveScroll(): void
  restoreScroll(): void
  /**
   * `true` once `dispose()` ran. Pages read it before writing state from a
   * promise callback, so a request that was in flight at teardown cannot schedule
   * a React update on a root that no longer exists.
   */
  readonly disposed: boolean
  /** Frames scheduled and not yet run; the unload check asserts 0. */
  pendingFrames(): number
  /** Aborts every task, releases frames and observers; idempotent. */
  dispose(): void
}

const EMPTY_INPUTS: SnapshotInputs = {
  sort: 'created_desc',
  searchQuery: '',
  activeFolderPath: '',
  activeMediaRoot: '',
}

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === 'AbortError'
}

export function createHomeRuntime(
  ctx: FeatureContext,
  container: HTMLElement,
  restored: HomeSnapshot | null = null,
): HomeRuntime {
  const frames = createFrameScheduler(ctx)
  const api = createHomeApi(ctx)
  const motion = createGridMotionController({ lifetime: ctx.lifetime, root: container })

  const tasks = new Map<string, { controller: AbortController }>()
  const generations = new Map<string, number>()
  let disposed = false
  let inputs: SnapshotInputs = restored
    ? {
        sort: restored.sort,
        searchQuery: restored.searchQuery,
        activeFolderPath: restored.activeFolderPath,
        activeMediaRoot: restored.activeMediaRoot,
      }
    : EMPTY_INPUTS

  /** 只移除自己的记录：被新请求取代的旧请求收尾时，不能删掉新请求的控制器。 */
  const forget = (name: string, controller: AbortController) => {
    if (tasks.get(name)?.controller === controller) tasks.delete(name)
  }

  const abortTask = (name: string) => {
    const live = tasks.get(name)
    if (!live) return
    tasks.delete(name)
    live.controller.abort(new DOMException('superseded', 'AbortError'))
  }

  const track = <T>(name: string, task: (signal: AbortSignal) => Promise<T>): Promise<T> => {
    if (disposed) return Promise.reject(new DOMException('disposed', 'AbortError'))
    abortTask(name)
    const generation = (generations.get(name) ?? 0) + 1
    generations.set(name, generation)
    const controller = new AbortController()
    tasks.set(name, { controller })
    return task(controller.signal).then(
      value => {
        forget(name, controller)
        // A newer generation owns the state now: drop this result rather than
        // letting a slow response overwrite a fresh one (OBS-1).
        if (disposed || generations.get(name) !== generation) {
          throw new DOMException('superseded', 'AbortError')
        }
        return value
      },
      error => {
        forget(name, controller)
        throw error
      },
    )
  }

  const runtime: HomeRuntime = {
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
        activeFolderPath: inputs.activeFolderPath,
        activeMediaRoot: inputs.activeMediaRoot,
      }
    },
    track,
    searchScrape: (query, scraper, mediaRoot) =>
      track('scrape-search', signal =>
        api.searchScrape(query, scraper, mediaRoot, signal).then(data => data.results || []),
      ),
    excluded() {
      const raw = readShellJson<string[]>(ctx, 'mediatree_excluded')
      return new Set(Array.isArray(raw) ? raw.filter(item => typeof item === 'string') : [])
    },
    uiPrefs() {
      const raw = readShellJson<UiPrefsLike>(ctx, 'mediatree_ui_prefs')
      return raw && typeof raw === 'object' ? raw : {}
    },
    clearCache() {
      // Scoped to this feature and this scope: `ctx.api.clear()` cannot touch
      // another package's cache (K-05 fixed by construction).
      ctx.api.clear()
    },
    sortFolders(nodes, sort) {
      return sortHomeFolders(nodes, sort)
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
      for (const name of [...tasks.keys()]) abortTask(name)
      motion.dispose()
      frames.dispose()
    },
  }

  // A restored snapshot puts the scroll position back through a frame owned by
  // this mount: disposing before the frame runs cancels it, so a failed swap
  // cannot scroll a page that no longer exists.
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

/**
 * Reads the scroll position synchronously. `sdk/scroll.ts`'s `saveScrollPos()`
 * only writes to sessionStorage; a snapshot needs the value in the object as
 * well, because the key is derived from the URL and a swap may happen right
 * before the URL changes again.
 */
function readCurrentScroll(): { scrollY: number; scrollKey: string } {
  if (typeof window === 'undefined') return { scrollY: 0, scrollKey: '' }
  return {
    scrollY: Math.max(0, Math.round(window.scrollY || 0)),
    scrollKey: `scroll_${window.location.pathname}${window.location.search}`,
  }
}

/** Writes `mediatree_ui_prefs` through `storage.raw` (no prefix — CCR-002). */
export function saveUiPrefs(ctx: FeatureContext, prefs: UiPrefsLike): void {
  writeShellJson(ctx, 'mediatree_ui_prefs', {
    ...readShellJson<UiPrefsLike>(ctx, 'mediatree_ui_prefs'),
    ...prefs,
  })
}

/**
 * Home's folder ordering — the pre-F4 body verbatim (it sorts in place on the
 * already-filtered list, unlike `homeModel.ts`'s copy which returns a new one;
 * both exist because the page and the swap test read different call shapes).
 */
export function sortHomeFolders(nodes: FolderNode[], sort: HomeSort): FolderNode[] {
  const filtered = [...nodes]
  if (sort === 'name') {
    filtered.sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))
  } else if (sort === 'created_desc') {
    filtered.sort((a, b) => (b.created_max || '').localeCompare(a.created_max || ''))
  } else if (sort === 'created_asc') {
    filtered.sort((a, b) => (a.created_max || '').localeCompare(b.created_max || ''))
  } else if (sort === 'release_date_desc') {
    const toTs = (d?: string) => (d ? new Date(d).getTime() : 0)
    filtered.sort((a, b) => toTs(b.release_date_max) - toTs(a.release_date_max))
  } else if (sort === 'release_date_asc') {
    const toTs = (d?: string) => (d ? new Date(d).getTime() : 0)
    filtered.sort((a, b) => toTs(a.release_date_max) - toTs(b.release_date_max))
  } else if (sort === 'random') {
    for (let i = filtered.length - 1; i > 0; i--) {
      const j = Math.floor(Math.random() * (i + 1))
      ;[filtered[i], filtered[j]] = [filtered[j], filtered[i]]
    }
  }
  return filtered
}

export { isAbortError }
