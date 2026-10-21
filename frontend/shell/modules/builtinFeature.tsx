/**
 * The built-in bundle: `04-hot-swap.md` §6.1's fallback, and the thing that keeps
 * the app working against the Python backend (ADR-001).
 *
 * F1 moved the pages to `frontend/features/*` as plain React components. F4 turns
 * them into `FeatureModule`s one by one; F3 cannot wait for that, because the
 * swap protocol (§6.2) and the unload check (§6.3) only mean anything once a
 * feature owns a React root, a lifetime and a `dispose()`.
 *
 * So the shell wraps each page in a **thin adapter** that:
 * - creates its own React root (contract §9: "功能包在 mount 时自己创建 React root"),
 * - renders the page inside the shell's error boundary, inside a
 *   `HistoryRouter` over the shell's single history (so `useNavigate`,
 *   `useParams`, `useSearchParams`, `useLocation().state` keep working), and
 *   inside the shell's theater context bridge,
 * - implements `update()` as a props push, so `/detail/1 → /detail/2` re-renders
 *   instead of remounting,
 * - disposes by unmounting the root.
 *
 * Per-mount state lives in the closure created by `load()`, never at module
 * scope: two roots of the same feature must be able to coexist (the settings
 * drawer renders the home page underneath it).
 */

import { createElement, useSyncExternalStore, type ComponentType } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { Route, Routes, unstable_HistoryRouter as HistoryRouter } from 'react-router-dom'
import { FeatureErrorBoundary } from './FeatureErrorBoundary'
import { TheaterBridge } from '../theater'
import { createMaskedHistory, type ShellHistory } from './history'
import type { FeatureDescriptor, RawFeatureModule } from './descriptor'
import type { MountProps } from '../../sdk/context/types'

export interface BuiltinFeatureSpec {
  id: string
  version: string
  /** Route patterns the manifest uses for this feature (`['/detail/:id']`). */
  routes: string[]
  kind?: FeatureDescriptor['kind']
  component: ComponentType<Record<string, unknown>>
  /** Inner `<Route>` pattern; defaults to `routes[0]`. */
  pattern?: string
}

/**
 * Fills a route pattern with the params of the current match: `/detail/:id` +
 * `{id: '7'}` → `/detail/7`.
 *
 * Needed because each feature root has its own `HistoryRouter` and a `<Routes>` with
 * one `<Route>`. That router sees whatever the history says, and the history says
 * `/settings` when the drawer is open — so a home page mounted as the drawer's
 * background would match no route and render nothing. The feature's own view of the
 * location must be *its own route*, which is also what makes `useParams()` and
 * `useSearchParams()` behave exactly as they did inside the old single router.
 */
export function concretePath(pattern: string, params: Record<string, string>): string {
  if (!pattern || pattern === '*') return '/'
  const filled = pattern
    .split('/')
    .map(segment => {
      if (!segment.startsWith(':')) return segment
      const value = params[segment.slice(1)]
      return value === undefined ? '' : encodeURIComponent(value)
    })
    .filter((segment, index, all) => !(segment === '' && index === all.length - 1))
    .join('/')
  return filled.startsWith('/') ? filled || '/' : `/${filled}`
}

/** Stable `getSnapshot` result so `useSyncExternalStore` does not loop. */
interface PropsStore {
  get(): Record<string, unknown>
  set(props: Record<string, unknown>): void
  subscribe(cb: () => void): () => void
}

function createPropsStore(initial: Record<string, unknown>): PropsStore {
  let current = initial
  const listeners = new Set<() => void>()
  return {
    get: () => current,
    set(props) {
      current = props
      for (const listener of listeners) listener()
    },
    subscribe(cb) {
      listeners.add(cb)
      return () => {
        listeners.delete(cb)
      }
    },
  }
}

interface FeatureRootProps {
  spec: BuiltinFeatureSpec
  store: PropsStore
  history: ShellHistory
  onReset: () => void
}

function FeatureRoot({ spec, store, history, onReset }: FeatureRootProps) {
  return createElement(
    TheaterBridge,
    null,
    createElement(
      HistoryRouter,
      { history: history as never },
      createElement(FeatureRoute, { spec, store, onReset }),
    ),
  )
}

function FeatureRoute({ spec, store, onReset }: Omit<FeatureRootProps, 'history'>) {
  const props = useSyncExternalStore(store.subscribe, store.get, store.get)
  const pattern = spec.pattern ?? spec.routes[0] ?? '/'
  return createElement(
    Routes,
    null,
    createElement(Route, {
      path: pattern,
      element: createElement(
        FeatureErrorBoundary,
        { featureId: spec.id, onReset },
        createElement(spec.component, props),
      ),
    }),
  )
}

/**
 * Builds the `FeatureModule` for one mount. A new object is returned per load so
 * that two concurrent mounts of the same page cannot share a root.
 */
export function createBuiltinModule(
  spec: BuiltinFeatureSpec,
  options: { history: ShellHistory; onReset?: () => void },
): RawFeatureModule {
  let root: Root | null = null
  let store: PropsStore | null = null
  let lastProps: Record<string, unknown> = {}

  /**
   * The history this feature root renders against: the shell's history with the
   * location masked to the feature's own route. Navigation still goes through the
   * real history (so the shell reacts), but `useLocation()` inside the page sees its
   * own route, which is the view it had before the shell split it into its own root.
   *
   * Cached per pathname: `HistoryRouter` re-subscribes whenever the `history` prop
   * changes identity, so a fresh object per render would tear down and re-add the
   * listener on every keystroke.
   */
  let maskedHistory: ShellHistory | null = null
  let maskedPathname: string | null = null
  const featureHistory = (props: Record<string, unknown>): ShellHistory => {
    const base = (props.router as ShellHistory) ?? options.history
    const params = (props.params as Record<string, string>) ?? {}
    const pattern = spec.pattern ?? spec.routes[0] ?? '/'
    const pathname = concretePath(pattern, params)
    if (!maskedHistory || maskedPathname !== pathname) {
      maskedHistory = createMaskedHistory(base, () => ({ pathname, search: base.location.search }))
      maskedPathname = pathname
    }
    return maskedHistory
  }

  const render = (props: Record<string, unknown>) => {
    if (!root || !store) return
    lastProps = props
    root.render(
      createElement(FeatureRoot, {
        spec,
        store,
        history: featureHistory(props),
        onReset: options.onReset ?? (() => render(lastProps)),
      }),
    )
  }

  return {
    id: spec.id,
    version: spec.version,
    sdk: '1',
    routes: spec.routes,
    mount(el, _ctx, props) {
      store = createPropsStore((props ?? {}) as Record<string, unknown>)
      root = createRoot(el)
      render((props ?? {}) as Record<string, unknown>)
    },
    update(props) {
      if (store) store.set((props ?? {}) as Record<string, unknown>)
      else lastProps = (props ?? {}) as Record<string, unknown>
    },
    /**
     * Built-in pages keep their state in React state and in the shell's stores
     * (scroll position, ui prefs), so there is nothing page-owned to carry over
     * yet. F4/F6 give the real packages real snapshots.
     */
    snapshot() {
      return undefined
    },
    dispose() {
      const current = root
      root = null
      store = null
      if (current) current.unmount()
    },
  }
}

/** `MountProps` for a built-in mount, including the router the adapter needs. */
export function builtinMountProps(
  params: Record<string, string>,
  search: string,
  extras: Record<string, unknown>,
): MountProps {
  return { params, search, ...extras }
}
