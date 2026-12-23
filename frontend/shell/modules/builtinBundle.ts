/**
 * The built-in feature bundle — `04-hot-swap.md` §6.1's fallback, and the reason
 * the app keeps working against the Python backend (ADR-001).
 *
 * ## Where the built-in bundle comes from
 *
 * §6.1 says the built-in version comes from `dist/modules/`. That directory is
 * produced by the **build**, and F3 cannot change `vite.config.ts` (owned by F1,
 * `06 §3` red line 1). The bundle is therefore expressed as dynamic imports: Vite
 * emits one chunk per page, and they ship inside the APK by construction. The shell
 * fetches the current page first and the rest when idle ({@link prefetchBuiltinPages}).
 * Nothing in the contract depends on the file path — only on "the shell always has a
 * working copy of every feature"; F8 lands `dist/modules/` together with the server's
 * static route.
 *
 * ## Two kinds of entry
 *
 * F4 migrates pages one at a time, so the registry holds two shapes:
 *
 * - **real feature packages** (`home`, `browse`) — `createHomeFeature()` /
 *   `createBrowseFeature()` return a `FeatureModule` that owns its React root, its
 *   lifetime and a real `snapshot()`. They are registered as-is; nothing wraps
 *   them, because wrapping would swallow exactly the behaviour F4 exists to add
 *   (`04 §6.3`'s counters, §6.2's snapshot round trip).
 * - **not-yet-migrated pages** — still plain components, wrapped by
 *   `builtinFeature.tsx`'s adapter, which gives them a root and a `dispose()` so
 *   `04 §6.3` has something to unmount even before their own card lands.
 */

import type { ComponentType } from 'react'
import type { FeatureDescriptor, RawFeatureModule } from './descriptor'
import { createBuiltinModule } from './builtinFeature'
import type { ShellHistory } from './history'
import { BUILTIN_ROUTES } from './builtinRoutes'
import { SHELL_VERSION } from './shellInfo'

/**
 * Version of the built-in bundle. A built-in package has no version of its own
 * (`ADR-009`); it is the version of the shell that ships it, so a manifest
 * advertising the same version for an id means "this exact bundle is installed".
 */
export const BUILTIN_BUNDLE_VERSION = SHELL_VERSION

/**
 * Stand-in for the packages the playback lock pins but F6 has not created yet.
 *
 * `04 §6.2` names `player`, `extension-ass` and `extension-vr`, and the lock can only
 * pin a package the catalogue knows about. Today the player is a component *inside*
 * the detail page and the extensions are loaded by it, so there is nothing to mount —
 * but the catalogue entry has to exist for the pin to be real, and a placeholder that
 * renders nothing is the honest representation of "not yet migrated". F6 replaces
 * these three entries with the real bundles; the shell's side of the contract
 * (mount, dispose, pin) does not change.
 */
function PlaybackPlaceholder(): null {
  return null
}

/**
 * The not-yet-migrated pages, keyed by feature id. Kept separate from
 * {@link BUILTIN_ROUTES} so the route table stays importable in a plain unit test.
 */
type PageComponent = ComponentType<Record<string, unknown>>

const page = (load: () => Promise<{ default: unknown }>) => () =>
  load().then(module => module.default as PageComponent)

export const BUILTIN_COMPONENTS: Record<string, () => Promise<PageComponent>> = {
  folder: page(() => import('../../features/folder')),
  detail: page(() => import('../../features/detail')),
  favorites: page(() => import('../../features/favorites')),
  settings: page(() => import('../../features/settings')),
  health: page(() => import('../../features/health')),
  login: page(() => import('../../features/login')),
  setup: page(() => import('../../features/setup')),
  player: async () => PlaybackPlaceholder,
  'extension-ass': async () => PlaybackPlaceholder,
  'extension-vr': async () => PlaybackPlaceholder,
}

/**
 * Feature ids that ship as real packages (`FeatureModule`, `03 §9`). Everything
 * else in {@link BUILTIN_ROUTES} goes through the adapter until its own card
 * migrates it.
 */
export const BUILTIN_PACKAGE_IDS = ['home', 'browse'] as const

export function isBuiltinPackage(id: string): boolean {
  return (BUILTIN_PACKAGE_IDS as readonly string[]).includes(id)
}

export function builtinDescriptor(id: string): FeatureDescriptor | null {
  const route = BUILTIN_ROUTES.find(item => item.id === id)
  if (!route) return null
  return {
    id,
    version: BUILTIN_BUNDLE_VERSION,
    kind: 'frontend-feature',
    source: 'builtin',
    entry: `builtin:${id}`,
    css: [],
    routes: [...route.routes],
    requires_api: [],
  }
}

export function builtinDescriptors(): FeatureDescriptor[] {
  return BUILTIN_ROUTES.map(route => builtinDescriptor(route.id)).filter(
    (descriptor): descriptor is FeatureDescriptor => Boolean(descriptor),
  )
}

/**
 * Props handed to a built-in page. `router` is what the adapter needs to render the
 * page inside the shell's single history; `featureId` keeps error output readable.
 * The three callbacks are the props the pages declare today (`App.tsx` passed them
 * as JSX props).
 *
 * A real package ignores all of them: its `mount` reads `ctx` and the mount props
 * the shell already supplies (`params` / `search`).
 */
export interface BuiltinMountExtras {
  onLogin?: () => void
  onComplete?: () => void
  onClose?: () => void
}

export function builtinPropsFor(
  featureId: string,
  params: Record<string, string>,
  search: string,
  history: ShellHistory,
  extras: BuiltinMountExtras = {},
): Record<string, unknown> {
  const props: Record<string, unknown> = { params, search, featureId, router: history }
  if (featureId === 'login') props.onLogin = extras.onLogin ?? (() => {})
  if (featureId === 'setup') props.onComplete = extras.onComplete ?? (() => {})
  if (featureId === 'settings') {
    props.open = true
    props.onClose = extras.onClose ?? (() => {})
  }
  return props
}

/** Real packages, one factory call per mount (two roots of one page must coexist). */
async function createPackageModule(id: string): Promise<RawFeatureModule | null> {
  if (id === 'home') {
    const { createHomeFeature } = await import('../../features/home')
    return createHomeFeature(BUILTIN_BUNDLE_VERSION) as RawFeatureModule
  }
  if (id === 'browse') {
    const { createBrowseFeature } = await import('../../features/browse')
    return createBrowseFeature(BUILTIN_BUNDLE_VERSION) as RawFeatureModule
  }
  return null
}

/** 登录后常用的页面趁空闲先取好，之后切换页面不用等网络。 */
export function prefetchBuiltinPages(): void {
  const load = () => {
    void Promise.allSettled([
      import('../../features/home'),
      import('../../features/folder'),
      import('../../features/detail'),
      import('../../features/browse'),
      import('../../features/favorites'),
      import('../../features/settings'),
    ])
  }
  if (typeof window.requestIdleCallback === 'function') window.requestIdleCallback(load, { timeout: 5000 })
  else window.setTimeout(load, 2000)
}

/**
 * The built-in loader registry. Each entry returns a **fresh** `FeatureModule`
 * object, because two roots of the same page must never share a React root (the
 * settings drawer renders on top of the page underneath it).
 *
 * For adapter-wrapped pages the module's `mount` is wrapped so the adapter always
 * receives the shell's history (`router`) and `featureId`: the mount point knows the
 * route but not the shell internals, and the adapter needs the history to place the
 * page in the router context. Wrapping here instead of at every call site keeps the
 * runtime ignorant of built-in specifics.
 */
export function createBuiltinRegistry(options: {
  history: ShellHistory
}): Record<string, () => Promise<RawFeatureModule>> {
  const registry: Record<string, () => Promise<RawFeatureModule>> = {}
  for (const route of BUILTIN_ROUTES) {
    const loadComponent = BUILTIN_COMPONENTS[route.id]
    const isPackage = isBuiltinPackage(route.id)
    if (!loadComponent && !isPackage) continue
    registry[route.id] = async () => {
      const asPackage = await createPackageModule(route.id)
      if (asPackage) return asPackage
      const component = await loadComponent!()
      const module = createBuiltinModule(
        {
          id: route.id,
          version: BUILTIN_BUNDLE_VERSION,
          routes: route.routes,
          component,
        },
        { history: options.history },
      )
      const mount = module.mount!
      const update = module.update
      return {
        ...module,
        mount(el, ctx, props, snapshot) {
          return mount(
            el,
            ctx,
            { router: options.history, featureId: route.id, ...(props ?? {}) },
            snapshot,
          )
        },
        update(props) {
          return update?.({ router: options.history, featureId: route.id, ...(props ?? {}) })
        },
      } as RawFeatureModule
    }
  }
  return registry
}

export type { ShellHistory }
