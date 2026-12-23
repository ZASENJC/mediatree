/**
 * The feature runtime: mount, dispose and hot-swap one feature package.
 *
 * Spec: `docs/rust-refactor/04-hot-swap.md` §6.2/§6.3, `03-contracts.md` §9.
 *
 * ```
 * swap():  old.snapshot() → old.dispose() (≤5s) → load(new.entry) → new.mount(el, ctx, props, snapshot)
 *          └─ new version fails → remount the old version and hand the snapshot back
 * ```
 *
 * Two properties are load-bearing:
 *
 * 1. **The old version must survive a failed swap.** §6.2 says a failed new
 *    version is remounted *from the snapshot*, so the runtime keeps the old module
 *    reference (and its descriptor) until the new one is mounted. Browsers cannot
 *    unload ESM, so "survive" means "we still hold the object".
 * 2. **The dispose budget is enforced.** A feature that hangs in `dispose()` must
 *    not wedge the shell; §6.2 gives it 5 seconds.
 *
 * The runtime is deliberately free of React: it is unit-tested directly
 * (`test/shell/runtime.test.ts`), and `FeatureMountPoint.tsx` is the only React
 * consumer.
 */

import {
  assertModuleShape,
  ensureStyles,
  type FeatureDescriptor,
  type FeatureLoader,
  type RawFeatureModule,
} from './descriptor'
import type { FeatureContext, MountProps } from '../../sdk/context/types'

/** `04 §6.2`: "old.dispose()（等待完成，限时 5 秒）". */
export const DISPOSE_TIMEOUT_MS = 5000

/**
 * Feature ids that make up playback (`04 §6.2`): the player itself and the two
 * extensions it loads, plus the subtitle font URL. While a playback page is open
 * these stay on the mounted version.
 */
export const PLAYBACK_FEATURE_IDS = ['player', 'extension-ass', 'extension-vr'] as const

export interface MountedFeature {
  descriptor: FeatureDescriptor
  module: RawFeatureModule
  context: FeatureContext
  element: HTMLElement
  props: MountProps
  /** Bumped on every mount so callbacks from an older mount can be ignored. */
  generation: number
}

export interface FeatureRuntimeState {
  featureId: string
  descriptor: FeatureDescriptor | null
  mounted: boolean
  /** Failure of the last mount attempt; `null` after a success. */
  error: Error | null
  /** Set while a swap is running. */
  swapping: boolean
  /** Why the last swap failed, kept so the panel can explain the rollback. */
  lastSwapError: Error | null
}

export type RuntimeStateListener = (state: FeatureRuntimeState) => void

export interface FeatureRuntimeOptions {
  loader: FeatureLoader
  /**
   * Creates the per-mount `FeatureContext`. A swap gets a **fresh** context
   * (fresh lifetime + cache), because the old lifetime is aborted by the old
   * feature's dispose.
   */
  createContext(descriptor: FeatureDescriptor, generation: number): FeatureContext | Promise<FeatureContext>
  disposeTimeoutMs?: number
  doc?: Document
}

export interface MountOptions {
  props?: MountProps
  /** Snapshot handed to `mount` when a swap carries one over. */
  snapshot?: unknown
}

/** `04 §6.3`'s four counters, plus whether the lifetime has been released. */
export interface LifetimeCounters {
  timeouts: number
  intervals: number
  listeners: number
  disposers: number
  disposed: boolean
}

export interface SwapResult {
  swapped: boolean
  /** `true` when the new version failed and the old one was remounted. */
  reloaded: boolean
  error: Error | null
}

const EMPTY_PROPS: MountProps = { params: {}, search: '' }

export class FeatureRuntime {
  private readonly loader: FeatureLoader
  private readonly createContextFn: FeatureRuntimeOptions['createContext']
  private readonly disposeTimeoutMs: number
  private readonly doc: Document | undefined
  private readonly mounted = new Map<string, MountedFeature>()
  private readonly states = new Map<string, FeatureRuntimeState>()
  /**
   * The lifetime of the most recent mount, kept after unmount on purpose.
   * `04 §6.3` asserts the **post-dispose** counters, so `stats()` has to stay
   * readable once the feature is gone; returning `null` would make the acceptance
   * check unprovable.
   */
  private readonly lifetimes = new Map<string, FeatureContext['lifetime']>()
  private readonly listeners = new Map<string, Set<RuntimeStateListener>>()
  /**
   * One operation per feature at a time.
   *
   * Mounts must be serialised for two concrete reasons: React 18's `StrictMode`
   * runs effects twice in development, and a fast navigation can request a second
   * mount while the first chunk is still loading. Two concurrent `createRoot()`
   * calls on the same element throw, and a mount that finishes after its region
   * was deactivated would leave an orphan root behind (§6.3).
   */
  private readonly queues = new Map<string, Promise<unknown>>()
  private generation = 0

  private enqueue<T>(featureId: string, operation: () => Promise<T>): Promise<T> {
    const previous = this.queues.get(featureId) ?? Promise.resolve()
    const next = previous.then(operation, operation)
    this.queues.set(
      featureId,
      next.then(
        () => undefined,
        () => undefined,
      ),
    )
    return next
  }

  constructor(options: FeatureRuntimeOptions) {
    this.loader = options.loader
    this.createContextFn = options.createContext
    this.disposeTimeoutMs = options.disposeTimeoutMs ?? DISPOSE_TIMEOUT_MS
    this.doc = options.doc
  }

  state(featureId: string): FeatureRuntimeState {
    const existing = this.states.get(featureId)
    if (existing) return existing
    const fresh: FeatureRuntimeState = {
      featureId,
      descriptor: null,
      mounted: false,
      error: null,
      swapping: false,
      lastSwapError: null,
    }
    this.states.set(featureId, fresh)
    return fresh
  }

  subscribeState(featureId: string, listener: RuntimeStateListener): () => void {
    let set = this.listeners.get(featureId)
    if (!set) {
      set = new Set()
      this.listeners.set(featureId, set)
    }
    set.add(listener)
    return () => {
      set!.delete(listener)
      if (set!.size === 0) this.listeners.delete(featureId)
    }
  }

  /**
   * Lifetime counters — the numbers `04 §6.3` asserts on.
   *
   * While mounted these are the live counts; after `unmount()` they are the
   * **disposed** feature's final counts, which must all read zero. `disposed` is
   * included so a check cannot pass by reading an empty object.
   */
  stats(featureId: string): LifetimeCounters | null {
    const lifetime = this.mounted.get(featureId)?.context.lifetime ?? this.lifetimes.get(featureId)
    if (!lifetime) return null
    const { timeouts, intervals, listeners, disposers, disposed } = lifetime.stats()
    return { timeouts, intervals, listeners, disposers, disposed }
  }

  descriptor(featureId: string): FeatureDescriptor | null {
    return this.mounted.get(featureId)?.descriptor ?? null
  }

  isMounted(featureId: string): boolean {
    return this.mounted.has(featureId)
  }

  /** 是否正挂在 `element` 上。同一功能换了挂载点后，旧挂载点不能再动它。 */
  isMountedIn(featureId: string, element: HTMLElement): boolean {
    return this.mounted.get(featureId)?.element === element
  }

  mountedIds(): string[] {
    return [...this.mounted.keys()]
  }

  /** Mounts `descriptor` into `element`, replacing any previous instance. */
  mount(
    descriptor: FeatureDescriptor,
    element: HTMLElement,
    options: MountOptions = {},
  ): Promise<MountedFeature> {
    return this.enqueue(descriptor.id, () => this.mountNow(descriptor, element, options))
  }

  private async mountNow(
    descriptor: FeatureDescriptor,
    element: HTMLElement,
    options: MountOptions = {},
  ): Promise<MountedFeature> {
    if (this.mounted.has(descriptor.id)) await this.unmountNow(descriptor.id)

    this.patch(descriptor.id, { descriptor, mounted: false, error: null })
    const generation = ++this.generation

    let module: RawFeatureModule
    try {
      module = assertModuleShape(descriptor, await this.loader.load(descriptor))
    } catch (error) {
      this.patch(descriptor.id, { error: asError(error), mounted: false })
      throw error
    }
    if (this.doc) ensureStyles(descriptor, this.doc)

    const context = await this.createContextFn(descriptor, generation)
    this.lifetimes.set(descriptor.id, context.lifetime)
    const props = options.props ?? EMPTY_PROPS
    try {
      await module.mount!(element, context, props, options.snapshot)
    } catch (error) {
      // Release the context so a retry starts from clean counters (§6.3).
      await context.lifetime.dispose().catch(() => {})
      this.patch(descriptor.id, { error: asError(error), mounted: false })
      throw error
    }

    const record: MountedFeature = { descriptor, module, context, element, props, generation }
    this.mounted.set(descriptor.id, record)
    this.patch(descriptor.id, { mounted: true, error: null, descriptor })
    return record
  }

  /**
   * §6.2 teardown: `snapshot()` (when asked), then `dispose()`, then the context
   * lifetime — each within the 5 second budget.
   *
   * Disposing the lifetime is what makes `§6.3` true: timers, listeners,
   * disposers and the `AbortSignal` all belong to it, so even a feature that
   * forgets a scoped timer is caught by `stats()`.
   */
  unmount(featureId: string, options: { snapshot?: boolean } = {}): Promise<unknown> {
    return this.enqueue(featureId, () => this.unmountNow(featureId, options))
  }

  /** 挂载点消失时调用：只卸载仍挂在这个元素上的实例。 */
  unmountFrom(featureId: string, element: HTMLElement): Promise<unknown> {
    return this.enqueue(featureId, async () => {
      if (this.isMountedIn(featureId, element)) await this.unmountNow(featureId)
    })
  }

  private async unmountNow(featureId: string, options: { snapshot?: boolean } = {}): Promise<unknown> {
    const record = this.mounted.get(featureId)
    if (!record) return undefined

    let snapshot: unknown
    if (options.snapshot && typeof record.module.snapshot === 'function') {
      try {
        snapshot = record.module.snapshot()
      } catch (error) {
        console.error(`[shell:${featureId}] snapshot() failed`, error)
      }
    }

    try {
      await withTimeout(
        Promise.resolve(record.module.dispose!()),
        this.disposeTimeoutMs,
        `${featureId}.dispose()`,
      )
    } catch (error) {
      console.error(`[shell:${featureId}] dispose() failed or timed out`, error)
    }

    try {
      await withTimeout(
        record.context.lifetime.dispose(),
        this.disposeTimeoutMs,
        `${featureId}.lifetime.dispose()`,
      )
    } catch (error) {
      console.error(`[shell:${featureId}] context lifetime dispose failed`, error)
    }

    this.mounted.delete(featureId)
    this.patch(featureId, { mounted: false })
    return snapshot
  }

  /**
   * Hot swap with rollback (`04 §6.2`).
   *
   * `canSwap` is the safe-point gate: when it returns `false` the swap does not
   * happen at all and the caller keeps the current version (no teardown, no
   * snapshot) — a swap that starts and then aborts would leave the page blank.
   */
  swap(
    featureId: string,
    next: FeatureDescriptor,
    element: HTMLElement,
    options: { props?: MountProps; canSwap?: () => boolean } = {},
  ): Promise<SwapResult> {
    return this.enqueue(featureId, () => this.swapNow(featureId, next, element, options))
  }

  private async swapNow(
    featureId: string,
    next: FeatureDescriptor,
    element: HTMLElement,
    options: { props?: MountProps; canSwap?: () => boolean } = {},
  ): Promise<SwapResult> {
    const previous = this.mounted.get(featureId) ?? null
    const sameVersion =
      previous &&
      previous.descriptor.version === next.version &&
      previous.descriptor.entry === next.entry
    if (sameVersion) return { swapped: false, reloaded: false, error: null }

    if (options.canSwap && !options.canSwap()) {
      return { swapped: false, reloaded: false, error: null }
    }

    this.patch(featureId, { swapping: true })
    const snapshot = previous ? await this.unmountNow(featureId, { snapshot: true }) : undefined
    const props = options.props ?? previous?.props

    try {
      await this.mountNow(next, element, { props, snapshot })
      this.patch(featureId, { swapping: false, lastSwapError: null })
      return { swapped: true, reloaded: false, error: null }
    } catch (error) {
      // §6.2: "新版本加载失败 → 重新挂载旧版本并把快照还给它".
      const failure = asError(error)
      this.patch(featureId, { swapping: false, lastSwapError: failure })
      if (!previous) {
        this.patch(featureId, { error: failure })
        return { swapped: false, reloaded: false, error: failure }
      }
      try {
        await this.mountNow(previous.descriptor, element, { props: previous.props, snapshot })
        this.patch(featureId, { error: null })
        return { swapped: false, reloaded: true, error: failure }
      } catch (reloadError) {
        console.error(`[shell:${featureId}] rollback mount failed`, reloadError)
        this.patch(featureId, { error: asError(reloadError) })
        return { swapped: false, reloaded: false, error: asError(reloadError) }
      }
    }
  }

  /** Pushes props into a mounted feature; returns `false` when it has no `update`. */
  async update(featureId: string, props: MountProps): Promise<boolean> {
    const record = this.mounted.get(featureId)
    if (!record) return false
    record.props = props
    if (typeof record.module.update !== 'function') return false
    try {
      await record.module.update(props)
      return true
    } catch (error) {
      this.patch(featureId, { error: asError(error) })
      return false
    }
  }

  async disposeAll(): Promise<void> {
    for (const featureId of [...this.mounted.keys()]) await this.unmount(featureId)
  }

  private patch(featureId: string, patch: Partial<FeatureRuntimeState>): void {
    const next = { ...this.state(featureId), ...patch, featureId }
    this.states.set(featureId, next)
    const set = this.listeners.get(featureId)
    if (!set) return
    for (const listener of [...set]) {
      try {
        listener(next)
      } catch (error) {
        console.error(`[shell:${featureId}] state listener failed`, error)
      }
    }
  }
}

/**
 * Playback lock (`04 §6.2`): while a playback page is open, the player feature and
 * `extension-ass` / `extension-vr`, plus the subtitle font URL, stay on the
 * currently mounted version.
 *
 * `acquire()`/`release()` are refcounted because both the page and the player can
 * claim the lock; it is released when the last holder leaves. Swaps requested
 * during the lock are **deferred**, not dropped: they run at the safe point right
 * after release, which is what "离开播放页后再切换" means.
 */
export class PlaybackLock {
  private holders = 0
  private fontUrl: string | null = null
  private readonly pending = new Map<string, () => void | Promise<void>>()

  acquire(fontUrl?: string): void {
    this.holders += 1
    if (fontUrl) this.fontUrl = fontUrl
  }

  release(): void {
    if (this.holders === 0) return
    this.holders -= 1
    if (this.holders > 0) return
    for (const [featureId, run] of [...this.pending]) {
      this.pending.delete(featureId)
      try {
        void run()
      } catch (error) {
        console.error(`[shell:${featureId}] deferred swap failed`, error)
      }
    }
  }

  get active(): boolean {
    return this.holders > 0
  }

  get holdersCount(): number {
    return this.holders
  }

  get subtitleFontUrl(): string | null {
    return this.fontUrl
  }

  /** `true` when this feature id is pinned by the lock. */
  locks(featureId: string): boolean {
    return this.holders > 0 && (PLAYBACK_FEATURE_IDS as readonly string[]).includes(featureId)
  }

  /** Runs `swap` now, or as soon as the lock is released. */
  defer(featureId: string, swap: () => void | Promise<void>): boolean {
    if (!this.locks(featureId)) {
      void swap()
      return false
    }
    this.pending.set(featureId, swap)
    return true
  }

  pendingIds(): string[] {
    return [...this.pending.keys()]
  }

  /** Test hook: drop the refcount without running pending swaps. */
  reset(): void {
    this.holders = 0
    this.fontUrl = null
    this.pending.clear()
  }
}

/** Races `promise` against a timer; a non-positive budget means "no limit". */
export async function withTimeout<T>(promise: Promise<T>, ms: number, label: string): Promise<T> {
  if (!Number.isFinite(ms) || ms <= 0) return promise
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(`${label} timed out after ${ms}ms`)), ms)
      }),
    ])
  } finally {
    if (timer) clearTimeout(timer)
  }
}

function asError(value: unknown): Error {
  return value instanceof Error ? value : new Error(String(value))
}
