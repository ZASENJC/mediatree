/**
 * Safe points (`04-hot-swap.md` §6.2).
 *
 * > 安全点：路由切换的时刻；或者当前功能包空闲（没有打开的弹窗、没有未提交的
 * > 表单、没有正在播放的视频）。
 *
 * The runtime never swaps on a timer. It swaps at one of two moments:
 *
 * 1. **Route change** — a navigation is the natural boundary; the feature about
 *    to be shown is not on screen yet, so tearing it down cannot be noticed.
 * 2. **Idle** — the mounted feature reports no modal, no dirty form and no
 *    playing video, and nothing else in the shell is busy.
 *
 * Idleness is *reported*, not guessed: `markBusy(kind)`/`markIdle(kind)` are
 * reference-counted so a component can claim a block on mount and release it on
 * unmount without coordinating with anything else. The player additionally holds
 * `PlaybackLock`, which is stricter than "busy": it also pins the version.
 */

export type BusyKind = 'modal' | 'form' | 'video' | 'player' | 'custom'

export interface SafePointSnapshot {
  route: string
  busy: Record<BusyKind, number>
  safe: boolean
  /** How long the current location has been stable, in ms. */
  routeAgeMs: number
}

export interface SafePointOptions {
  now?: () => number
  /**
   * A swap is only attempted once the location has been stable for this long, so
   * a burst of navigations (deep-link redirect, drawer open/close) triggers at
   * most one swap. `04 §6.2` says "路由切换的时刻"; switching once per settled
   * route is the same thing without a swap storm.
   */
  settleMs?: number
}

export class SafePointGate {
  private readonly counts = new Map<BusyKind, number>()
  private readonly listeners = new Set<(snapshot: SafePointSnapshot) => void>()
  private readonly now: () => number
  private readonly settleMs: number
  private route = '/'
  private routeSince: number

  constructor(options: SafePointOptions = {}) {
    this.now = options.now ?? (() => Date.now())
    this.settleMs = options.settleMs ?? 0
    this.routeSince = this.now()
  }

  setRoute(route: string): void {
    if (route === this.route) return
    this.route = route
    this.routeSince = this.now()
    this.notify()
  }

  markBusy(kind: BusyKind = 'custom'): void {
    this.counts.set(kind, (this.counts.get(kind) ?? 0) + 1)
    this.notify()
  }

  markIdle(kind: BusyKind = 'custom'): void {
    const next = (this.counts.get(kind) ?? 0) - 1
    if (next > 0) this.counts.set(kind, next)
    else this.counts.delete(kind)
    this.notify()
  }

  /** Scoped helper: `const release = gate.hold('modal')`. */
  hold(kind: BusyKind = 'custom'): () => void {
    this.markBusy(kind)
    let released = false
    return () => {
      if (released) return
      released = true
      this.markIdle(kind)
    }
  }

  isSafe(): boolean {
    if (this.counts.size > 0) return false
    return this.now() - this.routeSince >= this.settleMs
  }

  snapshot(): SafePointSnapshot {
    const busy = {} as Record<BusyKind, number>
    for (const kind of ['modal', 'form', 'video', 'player', 'custom'] as BusyKind[]) {
      busy[kind] = this.counts.get(kind) ?? 0
    }
    return {
      route: this.route,
      busy,
      safe: this.isSafe(),
      routeAgeMs: this.now() - this.routeSince,
    }
  }

  onChange(cb: (snapshot: SafePointSnapshot) => void): () => void {
    this.listeners.add(cb)
    return () => {
      this.listeners.delete(cb)
    }
  }

  /**
   * Resolves once the gate is safe. Used by `FeatureMountPoint` when a swap has
   * to wait: it re-evaluates on every busy/route change instead of polling.
   */
  whenSafe(signal?: AbortSignal): Promise<void> {
    if (this.isSafe()) return Promise.resolve()
    return new Promise<void>(resolve => {
      const done = () => {
        unsubscribe()
        signal?.removeEventListener('abort', done)
        resolve()
      }
      const unsubscribe = this.onChange(() => {
        if (this.isSafe()) done()
      })
      signal?.addEventListener('abort', done, { once: true })
    })
  }

  reset(): void {
    this.counts.clear()
    this.listeners.clear()
    this.route = '/'
    this.routeSince = this.now()
  }

  private notify(): void {
    const snapshot = this.snapshot()
    for (const listener of this.listeners) listener(snapshot)
  }
}
