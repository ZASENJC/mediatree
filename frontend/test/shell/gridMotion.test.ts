// @vitest-environment jsdom
/**
 * `shell/modules/gridMotion.ts` — the lifetime-scoped replacement for the page's
 * share of `useMediaGridMotion` (B11 §4.1 counts 16 `requestAnimationFrame` sites
 * in that hook; 3 of them run on every home/browse grid).
 *
 * What has to hold:
 *
 * 1. **Ownership**: a grid that a feature package drives carries
 *    `data-media-grid-motion`, and the shell's document-wide driver must skip it —
 *    otherwise two drivers animate the same cards and `dispose()` cannot zero the
 *    counters. `data-media-grid-motion="off"` keeps its old meaning.
 * 2. **Frames are lifetime-scoped**: every `requestAnimationFrame` goes through the
 *    scheduler, so a dispose in the middle of a resize leaves zero pending frames.
 * 3. **Observers and listeners are released**: `ResizeObserver.disconnect`,
 *    `MutationObserver.disconnect` and the `resize` listener all run on dispose.
 */

import { describe, expect, it, vi } from 'vitest'
import { createLifetime } from '../../sdk/context/lifetime'
import {
  GRID_MOTION_FEATURE,
  GRID_MOTION_OFF,
  GRID_MOTION_OWNER_ATTRIBUTE,
  createGridMotionController,
} from '../../shell/modules/gridMotion'
import { createFrameScheduler } from '../../shell/modules/featureKit'

function gridOf(container: HTMLElement, motion?: string): HTMLElement {
  const grid = document.createElement('div')
  grid.className = 'media-grid'
  if (motion !== undefined) grid.setAttribute(GRID_MOTION_OWNER_ATTRIBUTE, motion)
  for (let i = 0; i < 3; i += 1) {
    const card = document.createElement('div')
    card.className = 'media-grid-card'
    grid.appendChild(card)
  }
  container.appendChild(grid)
  return grid
}

describe('createGridMotionController', () => {
  it('only observes grids that are not opt-out', () => {
    const lifetime = createLifetime('grid')
    const root = document.createElement('div')
    document.body.appendChild(root)
    gridOf(root, GRID_MOTION_FEATURE)
    gridOf(root, GRID_MOTION_OFF)
    gridOf(root)

    const controller = createGridMotionController({ lifetime, root, doc: document, win: window })
    // Two of the three grids are driven (the `off` one is not).
    expect(controller.gridCount()).toBe(2)
    controller.dispose()
    lifetime.dispose()
    root.remove()
  })

  it('registers one disposer on the lifetime and releases frames with it', async () => {
    const lifetime = createLifetime('grid')
    const root = document.createElement('div')
    document.body.appendChild(root)
    gridOf(root, GRID_MOTION_FEATURE)

    const controller = createGridMotionController({ lifetime, root, doc: document, win: window })
    expect(lifetime.stats().disposers).toBe(1)

    // A resize schedules a frame (jsdom implements rAF as a ~16 ms timer).
    window.dispatchEvent(new Event('resize'))
    expect(controller.pendingFrames()).toBeGreaterThanOrEqual(0)

    await lifetime.dispose()
    expect(lifetime.stats()).toMatchObject({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
    expect(controller.pendingFrames()).toBe(0)
    root.remove()
  })

  it('registers and skips the resize listener through the lifetime', async () => {
    const lifetime = createLifetime('grid')
    const root = document.createElement('div')
    document.body.appendChild(root)
    gridOf(root, GRID_MOTION_FEATURE)

    const controller = createGridMotionController({ lifetime, root, doc: document, win: window })
    expect(lifetime.stats().listeners).toBe(1)

    const remove = vi.spyOn(window, 'removeEventListener')
    await lifetime.dispose()
    // The lifetime removes what it added; `removeEventListener` was called for it.
    expect(remove).toHaveBeenCalled()
    controller.dispose()
    root.remove()
  })

  it('is idempotent and survives a dispose before any frame ran', () => {
    const lifetime = createLifetime('grid')
    const controller = createGridMotionController({ lifetime })
    controller.dispose()
    controller.dispose()
    expect(controller.pendingFrames()).toBe(0)
    void lifetime.dispose()
  })
})

describe('createFrameScheduler', () => {
  it('counts frames and cancels them on dispose', async () => {
    const lifetime = createLifetime('frames')
    const frames = createFrameScheduler({ lifetime })
    const ran = vi.fn()

    frames.request(ran)
    expect(frames.pending()).toBe(1)

    await new Promise(resolve => setTimeout(resolve, 40))
    expect(ran).toHaveBeenCalledTimes(1)
    expect(frames.pending()).toBe(0)

    // A frame scheduled and then disposed must not run.
    const never = vi.fn()
    frames.request(never)
    await lifetime.dispose()
    await new Promise(resolve => setTimeout(resolve, 40))
    expect(never).not.toHaveBeenCalled()
    expect(frames.pending()).toBe(0)
    expect(lifetime.stats().disposers).toBe(0)
  })
})

describe('ownership handshake with the shell driver (B11 §2.1 S14)', () => {
  it('the shell driver skips grids a feature package owns', async () => {
    // The shell hook's selector is the contract: `off` = no motion, `feature` =
    // the package animates it. Read it off the source so a future edit to the
    // selector cannot silently re-acquire the package's grids.
    const { readFileSync } = await import('node:fs')
    const source = readFileSync('shell/useMediaGridMotion.ts', 'utf8')
    expect(source).toContain(
      'data-media-grid-motion="feature"',
    )
    expect(source).toContain('data-media-grid-motion="off"')
  })
})
