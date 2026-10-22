/**
 * Lifetime-scoped FLIP motion for `.media-grid` cards.
 *
 * `shell/useMediaGridMotion.ts` is the app-wide driver the shell installs once
 * (S14 in `specs/frontend-inventory.md` §2.1): it watches `document.body` because
 * it has to animate layout shifts that happen *across* page transitions.
 *
 * A feature package cannot use it. `04-hot-swap.md` §6.3 requires that
 * `dispose()` returns every counter to its pre-mount value, and the hook's 16
 * `requestAnimationFrame` call sites (B11 §4.1) belong to whichever tree owns
 * them. So the same translate-only FLIP algorithm is exposed here as a
 * controller that
 *
 * - creates **every** frame through {@link GridMotionController.pendingFrames},
 *   which is cancellable in one call,
 * - scopes its observers to the feature's mount element instead of the whole
 *   document, and
 * - registers all of its teardown work on `ctx.lifetime`, so the package's
 *   `dispose()` leaves no frame, observer or listener behind.
 *
 * ## Ownership handshake with the shell driver
 *
 * A `.media-grid` element that carries `data-media-grid-motion` is driven by a
 * feature package; `useMediaGridMotion` only claims grids **without** the
 * attribute. `data-media-grid-motion="off"` keeps its old meaning for both
 * drivers: no motion at all.
 *
 * Constants and geometry are the shell hook's, unchanged — the animation must
 * look identical whichever driver owns the grid (that is what
 * `test/theme.test.ts` pins for the shell hook, and `gridMotion.test.ts` pins
 * here).
 */

import type { FeatureLifetime } from '../../sdk/context/types'

type CardRect = {
  left: number
  top: number
}

type AnimatedCard = HTMLElement & {
  __mediaGridAnimationCount?: number
}

const MOVE_THRESHOLD_PX = 0.5
const LAYOUT_MOTION_FPS = 60
const FRAME_MS = 1000 / LAYOUT_MOTION_FPS
const ANIMATION_FRAMES = 18
const ANIMATION_MS = Math.round(ANIMATION_FRAMES * FRAME_MS)
const ANIMATION_EASING = 'cubic-bezier(0.22, 1, 0.36, 1)'
const RESIZE_TRACK_FRAMES = 24
const RESIZE_TRACK_MS = Math.round(RESIZE_TRACK_FRAMES * FRAME_MS)

/** Attribute a feature package sets on the grids it drives. */
export const GRID_MOTION_OWNER_ATTRIBUTE = 'data-media-grid-motion'
/** Ownership value that disables motion entirely (the pre-F4 opt-out). */
export const GRID_MOTION_OFF = 'off'
/** Value a feature package uses for grids it drives itself. */
export const GRID_MOTION_FEATURE = 'feature'

const GRID_SELECTOR = `.media-grid:not([${GRID_MOTION_OWNER_ATTRIBUTE}="${GRID_MOTION_OFF}"])`

export interface GridMotionOptions {
  /** `ctx.lifetime`: every frame, listener and observer is released with it. */
  lifetime: FeatureLifetime
  /** Subtree the controller drives; normally the feature's mount element. */
  root?: ParentNode | null
  /** Defaults to `document`. Injectable for tests. */
  doc?: Document
  /** Defaults to `window`. Injectable for tests. */
  win?: Window & typeof globalThis
}

export interface GridMotionController {
  /** Runs the pending measurement synchronously (no frame). */
  flush(): void
  /** Live `requestAnimationFrame` handles; the unload check asserts 0. */
  pendingFrames(): number
  /** Grids currently observed. */
  gridCount(): number
  /** Idempotent; also registered on the lifetime. */
  dispose(): void
}

function getCards(grid: Element): HTMLElement[] {
  return Array.from(grid.querySelectorAll<HTMLElement>(':scope > .media-grid-card'))
}

function isGridEntranceAnimating(grid: Element): boolean {
  return Boolean(grid.closest('.is-home-opening, .is-browse-opening'))
}

function getDocumentCardRect(card: HTMLElement, win: Window & typeof globalThis): CardRect {
  const rect = card.getBoundingClientRect()
  return {
    left: rect.left + win.scrollX,
    top: rect.top + win.scrollY,
  }
}

function readTransformOffset(transform: string): CardRect {
  if (transform === 'none' || typeof DOMMatrixReadOnly === 'undefined') return { left: 0, top: 0 }
  try {
    const matrix = new DOMMatrixReadOnly(transform)
    return { left: matrix.m41, top: matrix.m42 }
  } catch {
    return { left: 0, top: 0 }
  }
}

function getDocumentCardLayoutRect(
  card: HTMLElement,
  win: Window & typeof globalThis,
  activeOffset?: CardRect,
): CardRect {
  const rect = getDocumentCardRect(card, win)
  const offset = activeOffset ?? readTransformOffset(getComputedStyle(card).transform)
  return {
    left: rect.left - offset.left,
    top: rect.top - offset.top,
  }
}

/**
 * The controller. Everything inside the closure is per-mount: two mounts of the
 * same feature never share observers or frames (the settings drawer renders the
 * home page underneath itself).
 */
export function createGridMotionController(options: GridMotionOptions): GridMotionController {
  const lifetime = options.lifetime
  const win = options.win ?? (typeof window !== 'undefined' ? (window as Window & typeof globalThis) : null)
  const doc = options.doc ?? win?.document ?? (typeof document !== 'undefined' ? document : null)
  const root = options.root ?? doc

  const frames = new Set<number>()
  const grids = new Set<Element>()
  const disposers: Array<() => void> = []
  let disposed = false

  let lastRects = new WeakMap<HTMLElement, CardRect>()
  let animationFrame = 0
  let resizeFrame = 0
  let resizeTrackingUntil = 0
  let lastViewportWidth = win?.innerWidth ?? 0

  const requestFrame = (handler: (timestamp: number) => void): number => {
    if (disposed || !win) return 0
    const id = win.requestAnimationFrame(timestamp => {
      frames.delete(id)
      if (!disposed) handler(timestamp)
    })
    frames.add(id)
    return id
  }

  const cancelFrame = (id: number): void => {
    if (!id) return
    frames.delete(id)
    win?.cancelAnimationFrame(id)
  }

  const readRects = (): WeakMap<HTMLElement, CardRect> => {
    const rects = new WeakMap<HTMLElement, CardRect>()
    for (const grid of grids) {
      for (const card of getCards(grid)) {
        if (!win) break
        rects.set(card, getDocumentCardLayoutRect(card, win))
      }
    }
    return rects
  }

  const animateGridShift = (
    grid: Element,
    beforeRects: WeakMap<HTMLElement, CardRect>,
    nextRects: WeakMap<HTMLElement, CardRect>,
  ): void => {
    if (!win) return
    if (isGridEntranceAnimating(grid)) {
      for (const card of getCards(grid)) {
        nextRects.set(card, getDocumentCardLayoutRect(card, win))
      }
      return
    }

    for (const card of getCards(grid)) {
      const before = beforeRects.get(card)
      const animatedCard = card as AnimatedCard
      const activeTransform = getComputedStyle(card).transform
      const activeOffset = readTransformOffset(activeTransform)

      const afterLayout = getDocumentCardLayoutRect(card, win, activeOffset)
      nextRects.set(card, afterLayout)
      if (!before && activeTransform === 'none') continue

      const dx = (before?.left ?? afterLayout.left) - afterLayout.left
      const dy = (before?.top ?? afterLayout.top) - afterLayout.top
      const fromX = dx + activeOffset.left
      const fromY = dy + activeOffset.top
      if (Math.abs(dx) < MOVE_THRESHOLD_PX && Math.abs(dy) < MOVE_THRESHOLD_PX) continue

      card.classList.add('is-layout-animating')
      animatedCard.__mediaGridAnimationCount = (animatedCard.__mediaGridAnimationCount || 0) + 1
      const animation = card.animate(
        [
          { transform: `translate3d(${fromX}px, ${fromY}px, 0)` },
          { transform: 'translate3d(0, 0, 0)' },
        ],
        {
          duration: ANIMATION_MS,
          easing: ANIMATION_EASING,
        },
      )
      const cleanup = () => {
        animatedCard.__mediaGridAnimationCount = Math.max((animatedCard.__mediaGridAnimationCount || 1) - 1, 0)
        if (animatedCard.__mediaGridAnimationCount > 0) return
        delete animatedCard.__mediaGridAnimationCount
        card.classList.remove('is-layout-animating')
      }
      animation.addEventListener('finish', cleanup, { once: true })
      animation.addEventListener('cancel', cleanup, { once: true })
    }
  }

  const runAnimation = (): void => {
    const nextRects = new WeakMap<HTMLElement, CardRect>()
    for (const grid of Array.from(grids)) animateGridShift(grid, lastRects, nextRects)
    lastRects = nextRects
  }

  const runAnimationNow = (): void => {
    if (animationFrame) {
      cancelFrame(animationFrame)
      animationFrame = 0
    }
    runAnimation()
  }

  const runAnimationFrame = (): void => {
    animationFrame = 0
    runAnimationNow()
  }

  const scheduleAnimationFrame = (): void => {
    if (animationFrame || disposed) return
    animationFrame = requestFrame(runAnimationFrame)
  }

  const trackResizeMotion = (timestamp: number): void => {
    if (!win) return
    resizeFrame = 0
    const currentViewportWidth = win.innerWidth
    if (currentViewportWidth !== lastViewportWidth) {
      lastViewportWidth = currentViewportWidth
      runAnimationNow()
    }
    if (timestamp < resizeTrackingUntil) {
      resizeFrame = requestFrame(trackResizeMotion)
    }
  }

  const scheduleResizeTracking = (): void => {
    if (!win) return
    resizeTrackingUntil = win.performance.now() + RESIZE_TRACK_MS
    if (resizeFrame) return
    resizeFrame = requestFrame(trackResizeMotion)
  }

  const handleWindowResize = (): void => {
    if (!win || win.innerWidth === lastViewportWidth) return
    lastViewportWidth = win.innerWidth
    scheduleAnimationFrame()
    scheduleResizeTracking()
  }

  const observeGrid = (grid: Element): void => {
    if (grids.has(grid)) return
    grids.add(grid)
    resizeObserver?.observe(grid)
  }

  const syncGrids = (): void => {
    if (!root) return
    const scope = root as ParentNode
    for (const grid of Array.from(scope.querySelectorAll(GRID_SELECTOR))) observeGrid(grid)
    for (const grid of Array.from(grids)) {
      if (!scope.contains(grid)) {
        grids.delete(grid)
        resizeObserver?.unobserve(grid)
      }
    }
  }

  const resizeObserver =
    typeof ResizeObserver !== 'undefined'
      ? new ResizeObserver(() => {
          if (!win) return
          lastViewportWidth = win.innerWidth
          scheduleAnimationFrame()
          scheduleResizeTracking()
        })
      : null

  const mutationObserver =
    typeof MutationObserver !== 'undefined'
      ? new MutationObserver(records => {
          const hasStructuralChange = records.some(
            record =>
              record.type === 'childList' &&
              (record.addedNodes.length > 0 || record.removedNodes.length > 0),
          )
          if (!hasStructuralChange) return
          syncGrids()
          scheduleAnimationFrame()
        })
      : null

  const teardown = (): void => {
    if (disposed) return
    disposed = true
    for (const id of Array.from(frames)) {
      frames.delete(id)
      win?.cancelAnimationFrame(id)
    }
    animationFrame = 0
    resizeFrame = 0
    while (disposers.length) {
      try {
        disposers.pop()!()
      } catch {
        // Teardown must never throw out of `dispose()`; the counter reset matters
        // more than an individual observer's failure.
      }
    }
    resizeObserver?.disconnect()
    mutationObserver?.disconnect()
    grids.clear()
  }

  // A package that never mounts inside a browser (SSR / a unit test without a
  // window) must not crash; it just has nothing to drive.
  if (!win || !doc) {
    return {
      flush() {},
      pendingFrames: () => 0,
      gridCount: () => 0,
      dispose: teardown,
    }
  }

  syncGrids()
  lastRects = readRects()
  mutationObserver?.observe(root as Node, { childList: true, subtree: true })
  lifetime.addEventListener(win as unknown as EventTarget, 'resize', handleWindowResize as EventListenerOrEventListenerObject, {
    passive: true,
  })

  // One disposer for the whole controller: the unload check reads
  // `lifetime.stats().disposers`, and this proves the frames were released by the
  // same lifetime that created them.
  lifetime.onDispose(teardown)

  return {
    flush() {
      runAnimationNow()
    },
    pendingFrames: () => frames.size,
    gridCount: () => grids.size,
    dispose() {
      teardown()
    },
  }
}
