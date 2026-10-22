/**
 * Browse as a real `FeatureModule` — `03-contracts.md` §9, `04-hot-swap.md` §6.
 *
 * Same shape as `features/home/feature.ts`: own React root, own lifetime, own
 * snapshot. Two things are specific to this page:
 *
 * - the URL is the source of truth for the filters (`?folder=&actress=&sort=…`),
 *   so `mount`/`update` read them from `props.search` and every change goes back
 *   out through `ctx.navigate` (CCR-001: a package may not own router state);
 * - the snapshot carries `page` as well as `sort`, because browse is paginated —
 *   `04 §6.2`'s "state restored after a swap" has to include which page of the
 *   list the user was looking at.
 */

import { defineFeature } from '../../sdk/context'
import { createFeatureRoot, featureElement } from '../../shell/modules/featureRoot'
import type { FeatureContext, FeatureModule, MountProps } from '../../sdk/context/types'
import BrowsePage, { type BrowsePageProps } from './Browse'
export type { BrowsePageProps }
import { createBrowseRuntime, type BrowseRuntime, type BrowseSnapshot } from './runtime'

export const BROWSE_FEATURE_ID = 'browse'
export const BROWSE_ROUTES = ['/browse']

function isSnapshot(value: unknown): value is BrowseSnapshot {
  if (!value || typeof value !== 'object') return false
  const candidate = value as Partial<BrowseSnapshot>
  return (
    typeof candidate.scrollY === 'number' &&
    typeof candidate.sort === 'string' &&
    typeof candidate.searchQuery === 'string'
  )
}

function emptySnapshot(): BrowseSnapshot {
  return {
    scrollY: 0,
    scrollKey: '',
    sort: 'created_desc',
    searchQuery: '',
    folder: '',
    page: 0,
  }
}

/**
 * One module object per mount: `/settings` can show another page underneath a
 * drawer while a browse root is alive elsewhere, and each root needs its own
 * runtime and therefore its own lifetime.
 */
export function createBrowseFeature(version: string): FeatureModule<BrowseSnapshot> {
  let root: ReturnType<typeof createFeatureRoot<BrowsePageProps>> | null = null
  let runtime: BrowseRuntime | null = null
  let mountProps: MountProps = { params: {}, search: '' }
  let lastSnapshot: BrowseSnapshot | null = null

  const module: FeatureModule<BrowseSnapshot> = {
    id: BROWSE_FEATURE_ID,
    version,
    sdk: '1',
    routes: BROWSE_ROUTES,

    mount(el, ctx, props, snapshot) {
      mountProps = props ?? { params: {}, search: '' }
      const restored = isSnapshot(snapshot) ? snapshot : null
      const next = createBrowseRuntime(ctx, el, restored)
      runtime = next
      root = createFeatureRoot<BrowsePageProps>({
        container: el,
        render: current => featureElement(BrowsePage, current),
      })
      root.update({ ctx, runtime: next, mountProps })
    },

    update(props) {
      mountProps = props ?? mountProps
      const current = requireRuntime()
      root?.update({ ctx: current.ctx, runtime: current, mountProps })
    },

    snapshot() {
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
      // Unmount the tree first, then release the lifetime-backed resources.
      currentRoot?.dispose()
      currentRuntime?.dispose()
    },
  }

  function requireRuntime(): BrowseRuntime {
    if (!runtime) throw new Error('[browse] runtime is not mounted')
    return runtime
  }

  return defineFeature(module)
}

export { isSnapshot }
