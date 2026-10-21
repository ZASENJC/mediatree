/**
 * `ctx.lifetime` — the basis of the F6 unload check (`04-hot-swap.md` §6.3):
 * after `dispose()` the live `setTimeout` / `setInterval` / listener counts must
 * be back to their pre-mount values.
 *
 * These tests use an `EventTarget` and `vi.useFakeTimers()` so the counts are
 * observable without a DOM.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createDisposedLifetime, createLifetime } from '../../sdk/context/lifetime'

describe('lifetime — timers are registered and cleared', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('counts a pending timeout, then drops it once it fires', () => {
    const lifetime = createLifetime('t')
    const fn = vi.fn()
    lifetime.setTimeout(fn, 100)
    expect(lifetime.stats().timeouts).toBe(1)

    vi.advanceTimersByTime(99)
    expect(fn).not.toHaveBeenCalled()

    vi.advanceTimersByTime(1)
    expect(fn).toHaveBeenCalledOnce()
    expect(lifetime.stats().timeouts).toBe(0)
  })

  it('clears pending timeouts on dispose so the callback never runs', async () => {
    const lifetime = createLifetime('t')
    const fn = vi.fn()
    lifetime.setTimeout(fn, 1000)
    expect(lifetime.stats().timeouts).toBe(1)

    await lifetime.dispose()
    expect(lifetime.stats().timeouts).toBe(0)

    vi.advanceTimersByTime(5000)
    expect(fn).not.toHaveBeenCalled()
  })

  it('clears intervals on dispose', async () => {
    const lifetime = createLifetime('t')
    const fn = vi.fn()
    lifetime.setInterval(fn, 10)
    vi.advanceTimersByTime(30)
    expect(fn).toHaveBeenCalledTimes(3)
    expect(lifetime.stats().intervals).toBe(1)

    await lifetime.dispose()
    vi.advanceTimersByTime(100)
    expect(fn).toHaveBeenCalledTimes(3)
    expect(lifetime.stats().intervals).toBe(0)
  })

  it('forwards extra arguments to the handler', () => {
    const lifetime = createLifetime('t')
    const fn = vi.fn()
    lifetime.setTimeout(fn, 5, 'a', 1)
    vi.advanceTimersByTime(5)
    expect(fn).toHaveBeenCalledWith('a', 1)
  })

  it('clearTimeout / clearInterval decrement the counters', () => {
    const lifetime = createLifetime('t')
    const timeout = lifetime.setTimeout(() => {}, 1000)
    const interval = lifetime.setInterval(() => {}, 1000)
    expect(lifetime.stats()).toMatchObject({ timeouts: 1, intervals: 1 })

    lifetime.clearTimeout(timeout)
    lifetime.clearInterval(interval)
    expect(lifetime.stats()).toMatchObject({ timeouts: 0, intervals: 0 })
  })

  it('refuses new timers after dispose', async () => {
    const lifetime = createLifetime('t')
    await lifetime.dispose()
    const fn = vi.fn()
    lifetime.setTimeout(fn, 1)
    lifetime.setInterval(fn, 1)
    vi.advanceTimersByTime(10)
    expect(fn).not.toHaveBeenCalled()
    expect(lifetime.stats()).toMatchObject({ timeouts: 0, intervals: 0 })
  })
})

describe('lifetime — listeners are paired with removals', () => {
  it('removes the listener on dispose', async () => {
    const lifetime = createLifetime('t')
    const target = new EventTarget()
    const spyAdd = vi.spyOn(target, 'addEventListener')
    const spyRemove = vi.spyOn(target, 'removeEventListener')
    const cb = vi.fn()

    lifetime.addEventListener(target, 'ping', cb)
    target.dispatchEvent(new Event('ping'))
    expect(cb).toHaveBeenCalledOnce()
    expect(lifetime.stats().listeners).toBe(1)

    await lifetime.dispose()
    expect(lifetime.stats().listeners).toBe(0)
    expect(spyAdd).toHaveBeenCalledOnce()
    expect(spyRemove).toHaveBeenCalledOnce()
    // Same reference + same capture flag: that is what makes the removal work.
    expect(spyRemove.mock.calls[0][0]).toBe('ping')
    expect(spyRemove.mock.calls[0][1]).toBe(cb)

    target.dispatchEvent(new Event('ping'))
    expect(cb).toHaveBeenCalledOnce()
  })

  it('preserves the capture flag on removal', async () => {
    const lifetime = createLifetime('t')
    const target = new EventTarget()
    const spyRemove = vi.spyOn(target, 'removeEventListener')
    lifetime.addEventListener(target, 'click', () => {}, { capture: true, once: true })
    await lifetime.dispose()
    const options = spyRemove.mock.calls[0][2]
    const capture = typeof options === 'object' ? options?.capture : options
    expect(capture).toBe(true)
  })

  it('does not double-register the same triple', async () => {
    const lifetime = createLifetime('t')
    const target = new EventTarget()
    const cb = vi.fn()
    lifetime.addEventListener(target, 'ping', cb)
    lifetime.addEventListener(target, 'ping', cb)
    expect(lifetime.stats().listeners).toBe(1)
    target.dispatchEvent(new Event('ping'))
    expect(cb).toHaveBeenCalledOnce()
    await lifetime.dispose()
  })

  it('counts listeners on different targets separately', async () => {
    const lifetime = createLifetime('t')
    const a = new EventTarget()
    const b = new EventTarget()
    const cb = vi.fn()
    lifetime.addEventListener(a, 'ping', cb)
    lifetime.addEventListener(b, 'ping', cb)
    expect(lifetime.stats().listeners).toBe(2)
    await lifetime.dispose()
    expect(lifetime.stats().listeners).toBe(0)
  })

  it('ignores registrations after dispose', async () => {
    const lifetime = createLifetime('t')
    await lifetime.dispose()
    const target = new EventTarget()
    const cb = vi.fn()
    lifetime.addEventListener(target, 'ping', cb)
    target.dispatchEvent(new Event('ping'))
    expect(cb).not.toHaveBeenCalled()
    expect(lifetime.stats().listeners).toBe(0)
  })
})

describe('lifetime — disposers and the AbortSignal', () => {
  it('runs disposers LIFO', async () => {
    const lifetime = createLifetime('t')
    const order: string[] = []
    lifetime.onDispose(() => void order.push('first'))
    lifetime.onDispose(() => void order.push('second'))
    lifetime.onDispose(() => void order.push('third'))
    await lifetime.dispose()
    expect(order).toEqual(['third', 'second', 'first'])
    expect(lifetime.stats().disposers).toBe(0)
  })

  it('awaits async disposers', async () => {
    const lifetime = createLifetime('t')
    let finished = false
    lifetime.onDispose(async () => {
      await new Promise(resolve => setTimeout(resolve, 5))
      finished = true
    })
    await lifetime.dispose()
    expect(finished).toBe(true)
  })

  it('keeps running after a disposer throws', async () => {
    const lifetime = createLifetime('t')
    const error = vi.spyOn(console, 'error').mockImplementation(() => {})
    const later = vi.fn()
    lifetime.onDispose(later)
    lifetime.onDispose(() => {
      throw new Error('boom')
    })
    await lifetime.dispose()
    expect(later).toHaveBeenCalledOnce()
    expect(error).toHaveBeenCalled()
  })

  it('aborts the signal', async () => {
    const lifetime = createLifetime('t')
    expect(lifetime.signal.aborted).toBe(false)
    await lifetime.dispose()
    expect(lifetime.signal.aborted).toBe(true)
    expect(lifetime.disposed).toBe(true)
  })

  it('is idempotent and returns the same promise', async () => {
    const lifetime = createLifetime('t')
    const disposer = vi.fn()
    lifetime.onDispose(disposer)
    const first = lifetime.dispose()
    const second = lifetime.dispose()
    expect(first).toBe(second)
    await first
    expect(disposer).toHaveBeenCalledOnce()
  })

  it('runs a late disposer immediately instead of leaking it', async () => {
    const lifetime = createLifetime('t')
    await lifetime.dispose()
    const late = vi.fn()
    lifetime.onDispose(late)
    expect(late).toHaveBeenCalledOnce()
  })

  it('createDisposedLifetime starts cancelled', () => {
    const lifetime = createDisposedLifetime()
    expect(lifetime.disposed).toBe(true)
    expect(lifetime.signal.aborted).toBe(true)
  })
})

describe('lifetime — the "everything back to zero" assertion F6 relies on', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('returns every counter to zero after dispose', async () => {
    const lifetime = createLifetime('player')
    const target = new EventTarget()

    const baseline = lifetime.stats()
    expect(baseline).toEqual({ timeouts: 0, intervals: 0, listeners: 0, disposers: 0, disposed: false })

    // A representative player-feature load: a few timers, an interval, some
    // listeners and two disposers.
    lifetime.setTimeout(() => {}, 100)
    lifetime.setTimeout(() => {}, 200)
    lifetime.setInterval(() => {}, 1000)
    lifetime.addEventListener(target, 'resize', () => {})
    lifetime.addEventListener(target, 'keydown', () => {})
    lifetime.onDispose(() => {})
    lifetime.onDispose(async () => {})

    expect(lifetime.stats()).toEqual({
      timeouts: 2,
      intervals: 1,
      listeners: 2,
      disposers: 2,
      disposed: false,
    })

    await lifetime.dispose()

    expect(lifetime.stats()).toEqual({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
  })
})
