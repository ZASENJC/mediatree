import type { FeatureLifetime, LifetimeStats } from './types'

type TimeoutId = ReturnType<typeof setTimeout>
type IntervalId = ReturnType<typeof setInterval>
type TimerId = TimeoutId | IntervalId

interface ListenerRecord {
  target: EventTarget
  type: string
  cb: EventListenerOrEventListenerObject
  options?: AddEventListenerOptions | boolean
}

/**
 * Scoped replacement for the global timer functions.
 *
 * The DOM typings let `setTimeout` take arbitrary extra arguments, so this is
 * typed with `Parameters<typeof setTimeout>` and forwards `...args`.
 */
export type ScopedSetTimeout = (handler: TimerHandler, timeout?: number, ...args: unknown[]) => TimeoutId

export type ScopedSetInterval = (handler: TimerHandler, timeout?: number, ...args: unknown[]) => IntervalId

const noop = () => {}

/**
 * Per-feature lifetime: one `AbortSignal` for requests, plus timers, event
 * listeners and arbitrary disposers, all released together by `dispose()`.
 *
 * Design notes:
 * - Timers are registered on creation and dropped when they fire (a fired
 *   `setTimeout` is no longer "active"), so `stats().timeouts` reflects the
 *   live count `04-hot-swap.md` §6.3 asks F7 to assert.
 * - `addEventListener` always books a matching `removeEventListener` with the
 *   same capture flag; calling it again with the same triple is a no-op, so a
 *   feature cannot accidentally double-count.
 * - Disposers run LIFO (later registrations may depend on earlier ones) and one
 *   throwing disposer does not prevent the rest from running.
 */
export function createLifetime(label = 'feature'): FeatureLifetime {
  const controller = new AbortController()
  const timeouts = new Set<TimeoutId>()
  const intervals = new Set<IntervalId>()
  const listeners = new Map<string, ListenerRecord>()
  const disposers: Array<() => void | Promise<void>> = []

  let disposed = false
  let disposing: Promise<void> | null = null

  const listenerKey = (record: ListenerRecord): string => {
    const capture = typeof record.options === 'object' ? !!record.options.capture : !!record.options
    // A WeakMap would be nicer, but a per-lifetime string key is enough and
    // keeps `stats()` cheap.
    listenersId.set(record.cb, listenersId.get(record.cb) ?? ++listenerSeq)
    return `${listenersId.get(record.cb)}|${record.type}|${capture ? 1 : 0}|${targetId(record.target)}`
  }

  const targetIds = new WeakMap<EventTarget, number>()
  const listenersId = new WeakMap<EventListenerOrEventListenerObject, number>()
  let targetSeq = 0
  let listenerSeq = 0
  const targetId = (target: EventTarget): number => {
    let id = targetIds.get(target)
    if (id === undefined) {
      id = ++targetSeq
      targetIds.set(target, id)
    }
    return id
  }

  const scopedSetTimeout: ScopedSetTimeout = (handler, timeout, ...args) => {
    if (disposed) return 0 as unknown as TimeoutId
    const id = setTimeout(() => {
      timeouts.delete(id)
      if (typeof handler === 'function') (handler as (...a: unknown[]) => void)(...args)
    }, timeout)
    timeouts.add(id)
    return id
  }

  const scopedSetInterval: ScopedSetInterval = (handler, timeout, ...args) => {
    if (disposed) return 0 as unknown as IntervalId
    const id = setInterval(
      typeof handler === 'function' ? () => (handler as (...a: unknown[]) => void)(...args) : handler,
      timeout,
    ) as unknown as IntervalId
    intervals.add(id)
    return id
  }

  const scopedClearTimeout = (id: TimerId | number | undefined) => {
    if (id === undefined || id === null) return
    timeouts.delete(id as TimeoutId)
    clearTimeout(id as TimeoutId)
  }

  const scopedClearInterval = (id: TimerId | number | undefined) => {
    if (id === undefined || id === null) return
    intervals.delete(id as IntervalId)
    clearInterval(id as IntervalId)
  }

  const scopedAddEventListener = (
    target: EventTarget,
    type: string,
    cb: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ) => {
    if (disposed) return
    const record: ListenerRecord = { target, type, cb, options }
    const key = listenerKey(record)
    if (listeners.has(key)) return
    listeners.set(key, record)
    target.addEventListener(type, cb, options)
  }

  const dispose = (): Promise<void> => {
    if (disposing) return disposing
    disposed = true
    disposing = (async () => {
      // Timers first: a pending timer may schedule more work.
      for (const id of timeouts) clearTimeout(id)
      timeouts.clear()
      for (const id of intervals) clearInterval(id)
      intervals.clear()

      // Then listeners, so no callback can re-enter while we tear down state.
      for (const record of listeners.values()) {
        try {
          record.target.removeEventListener(record.type, record.cb, record.options)
        } catch {
          // Detached targets throw on some engines; the listener is gone anyway.
        }
      }
      listeners.clear()

      // LIFO, and one failure must not skip the rest.
      while (disposers.length) {
        const fn = disposers.pop()!
        try {
          await fn()
        } catch (error) {
          console.error(`[lifetime:${label}] disposer failed`, error)
        }
      }

      controller.abort()
    })()
    return disposing
  }

  return {
    label,
    signal: controller.signal,
    setTimeout: scopedSetTimeout as unknown as typeof setTimeout,
    setInterval: scopedSetInterval as unknown as typeof setInterval,
    clearTimeout: scopedClearTimeout,
    clearInterval: scopedClearInterval,
    addEventListener: scopedAddEventListener as FeatureLifetime['addEventListener'],
    onDispose(fn) {
      if (disposed) {
        // Late registration: run immediately rather than leak. Synchronous on
        // purpose — a caller registering during teardown expects its cleanup to
        // have happened by the time the call returns. Async rejections are still
        // reported instead of becoming unhandled.
        try {
          const result = fn()
          if (result && typeof (result as Promise<void>).catch === 'function') {
            void (result as Promise<void>).catch(error =>
              console.error(`[lifetime:${label}] late disposer failed`, error),
            )
          }
        } catch (error) {
          console.error(`[lifetime:${label}] late disposer failed`, error)
        }
        return
      }
      disposers.push(fn)
    },
    dispose,
    get disposed() {
      return disposed
    },
    stats(): LifetimeStats {
      return {
        timeouts: timeouts.size,
        intervals: intervals.size,
        listeners: listeners.size,
        disposers: disposers.length,
        disposed,
      }
    },
  }
}

/** A lifetime that is already cancelled; useful for snapshots and tests. */
export function createDisposedLifetime(): FeatureLifetime {
  const lifetime = createLifetime('disposed')
  void lifetime.dispose()
  return lifetime
}

export { noop }
