/**
 * The React-root half of a real feature package.
 *
 * `03-contracts.md` §9: a feature package creates its own React root in `mount`
 * and calls `root.unmount()` in `dispose`. Doing that inline in every package
 * would duplicate three things that are easy to get subtly wrong:
 *
 * 1. **`update()` semantics.** The mount point pushes new props when the route
 *    changed but the feature did not. Re-rendering with a fresh element is right;
 *    re-creating the root is not (it would throw away scroll position, open menus
 *    and form state).
 * 2. **Ordering.** `dispose()` must unmount the tree **before** the package
 *    releases its lifetime; the other way round, an unmount effect that schedules
 *    a timer would do so on a dead lifetime.
 * 3. **Double dispose.** `04 §6.2` allows a swap to fail and re-mount the previous
 *    version, so `dispose()` has to be idempotent.
 *
 * The root lives in a closure created per `mount`, never at module scope: the
 * settings drawer renders the home page underneath itself, so two roots of the
 * same feature have to be able to coexist.
 */

import { createElement, type ComponentType, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'

export interface FeatureRootController<P> {
  /** Re-renders the tree with new props (`update()` / route change). */
  update(props: P): void
  /** Unmounts once; a second call is a no-op. */
  dispose(): void
  readonly disposed: boolean
}

export interface CreateFeatureRootOptions<P> {
  container: HTMLElement
  /** Builds the element for the given props. */
  render(props: P): ReactElement
  onError?(error: Error): void
}

function asError(error: unknown): Error {
  return error instanceof Error ? error : new Error(String(error))
}

export function createFeatureRoot<P>(options: CreateFeatureRootOptions<P>): FeatureRootController<P> {
  let root: Root | null = createRoot(options.container)
  let disposed = false

  const paint = (props: P) => {
    if (!root || disposed) return
    try {
      root.render(options.render(props))
    } catch (error) {
      options.onError?.(asError(error))
      throw error
    }
  }

  return {
    update(props) {
      paint(props)
    },
    dispose() {
      if (disposed) return
      disposed = true
      const instance = root
      root = null
      try {
        instance?.unmount()
      } catch (error) {
        options.onError?.(asError(error))
      }
    },
    get disposed() {
      return disposed
    },
  }
}

/** `createElement(Component, props)` without the `any` that `ComponentType` implies. */
export function featureElement<P extends object>(
  Component: ComponentType<P>,
  props: P,
): ReactElement {
  return createElement(Component, props)
}
