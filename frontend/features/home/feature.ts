/**
 * Home as a real `FeatureModule` — `03-contracts.md` §9, `04-hot-swap.md` §6.
 *
 * Before F4a the shell wrapped this page in `builtinFeature.tsx`'s adapter, which
 * gave it a React root and a `dispose()` but no snapshot and no lifetime of its
 * own. This file replaces that: the page now
 *
 * - owns its React root (`mount` creates it, `dispose` unmounts it),
 * - owns its side effects through `ctx.lifetime` and the package runtime, so
 *   `lifetime.stats()` returns to zero,
 * - carries a **real snapshot** (`04 §6.2`: `snapshot()` → `dispose()` →
 *   `mount(snapshot)`) containing the scroll position, the current sort and the
 *   last search keyword,
 * - declares `sdk: '1'` and its route (`['/']`), which the built-in registry and
 *   the manifest both read.
 *
 * `version` is the shell's bundle version (`ADR-009`: a built-in package has no
 * version of its own; it is the application package's), injected so this file does
 * not hard-code the number in two places.
 */

import { defineFeature } from '../../sdk/context'
import { createFeatureRoot, featureElement } from '../../shell/modules/featureRoot'
import type { FeatureContext, FeatureModule, MountProps } from '../../sdk/context/types'
import HomePage from './Home'
import { createHomeRuntime, type HomeRuntime, type HomeSnapshot, type HomeSort } from './runtime'

export const HOME_FEATURE_ID = 'home'
export const HOME_ROUTES = ['/']

const SORTS: HomeSort[] = [
  'name',
  'created_desc',
  'created_asc',
  'release_date_desc',
  'release_date_asc',
  'random',
]

function isSnapshot(value: unknown): value is HomeSnapshot {
  if (!value || typeof value !== 'object') return false
  const candidate = value as Partial<HomeSnapshot>
  return (
    typeof candidate.sort === 'string' &&
    SORTS.includes(candidate.sort as HomeSort) &&
    typeof candidate.scrollY === 'number' &&
    typeof candidate.searchQuery === 'string'
  )
}

/** Sort from the mount props' query string, matching the pre-F4 `useSearchParams`. */
function sortFromSearch(search: string): HomeSort {
  const value = new URLSearchParams(search || '').get('sort')
  return value && (SORTS as string[]).includes(value) ? (value as HomeSort) : 'created_desc'
}

export interface HomePageProps {
  ctx: FeatureContext
  runtime: HomeRuntime
  mountProps: MountProps
}

/**
 * Creates the module for **one mount**. A fresh object per call, because two home
 * roots must exist at the same time: `/settings` renders the home page underneath
 * the drawer, and each of them needs its own root, runtime and lifetime.
 */
export function createHomeFeature(version: string): FeatureModule<HomeSnapshot> {
  let root: ReturnType<typeof createFeatureRoot<HomePageProps>> | null = null
  let runtime: HomeRuntime | null = null
  let mountProps: MountProps = { params: {}, search: '' }
  let lastSnapshot: HomeSnapshot | null = null

  const module: FeatureModule<HomeSnapshot> = {
    id: HOME_FEATURE_ID,
    version,
    sdk: '1',
    routes: HOME_ROUTES,

    mount(el, ctx, props, snapshot) {
      mountProps = props ?? { params: {}, search: '' }
      // Only the snapshot the shell hands over — never a previous mount's state,
      // which would resurrect a scroll position the user has since left.
      const restored = isSnapshot(snapshot) ? snapshot : null
      const next = createHomeRuntime(ctx, el, restored)
      runtime = next
      root = createFeatureRoot<HomePageProps>({
        container: el,
        render: current => featureElement(HomePage, current),
      })
      root.update({ ctx, runtime: next, mountProps })
    },

    update(props) {
      mountProps = props ?? mountProps
      // A param-only navigation must not remount the root: the page keeps its
      // scroll, its open menu and its loaded data, exactly as `useSearchParams`
      // did before the split.
      root?.update({ ctx: requireRuntime().ctx, runtime: requireRuntime(), mountProps })
    },

    snapshot() {
      // Read from the still-mounted tree: `04 §6.2` calls this before `dispose()`.
      const value = runtime ? runtime.snapshot() : (lastSnapshot ?? emptySnapshot())
      lastSnapshot = value
      return value
    },

    dispose() {
      const currentRoot = root
      const currentRuntime = runtime
      if (currentRuntime) lastSnapshot = currentRuntime.snapshot()
      root = null
      runtime = null
      // Root first: React's cleanup effects may still schedule work, and they must
      // see a live lifetime. The runtime then releases timers, frames, observers
      // and in-flight requests; the shell releases the remaining lifetime.
      currentRoot?.dispose()
      currentRuntime?.dispose()
    },
  }

  function requireRuntime(): HomeRuntime {
    if (!runtime) throw new Error('[home] runtime is not mounted')
    return runtime
  }

  return defineFeature(module)
}

function emptySnapshot(): HomeSnapshot {
  return {
    scrollY: 0,
    scrollKey: '',
    sort: 'created_desc',
    searchQuery: '',
    activeFolderPath: '',
    activeMediaRoot: '',
  }
}

export { sortFromSearch, isSnapshot }
