// @vitest-environment jsdom
/**
 * `04-hot-swap.md` §6.2/§6.3 — the feature runtime.
 *
 * The acceptance criteria this file pins down:
 * - swap order is `snapshot → dispose → load → mount`, and the snapshot reaches the
 *   new `mount`;
 * - a failed new version remounts the **old** version **with its snapshot**;
 * - `dispose()` is bounded by 5 seconds;
 * - after unmount, `ctx.lifetime.stats()` is all zeros (`§6.3`'s unload check);
 * - the playback lock and the safe point both prevent a swap instead of breaking it.
 */
import { describe, expect, it, vi } from 'vitest'
import { FeatureRuntime, PlaybackLock, DISPOSE_TIMEOUT_MS, PLAYBACK_FEATURE_IDS } from '../../shell/modules/runtime'
import { FeatureLoadError, type FeatureDescriptor, type FeatureLoader, type RawFeatureModule } from '../../shell/modules/descriptor'
import { createLifetime } from '../../sdk/context/lifetime'
import type { FeatureContext, FeatureLifetime } from '../../sdk/context/types'

const descriptor = (overrides: Partial<FeatureDescriptor> = {}): FeatureDescriptor => ({
  id: 'home',
  version: '1.0.00',
  kind: 'frontend-feature',
  source: 'builtin',
  entry: 'builtin:home',
  css: [],
  routes: ['/'],
  requires_api: [],
  ...overrides,
})

interface Harness {
  runtime: FeatureRuntime
  element: HTMLElement
  lifetimes: FeatureLifetime[]
  calls: string[]
  loader: FeatureLoader
}

/**
 * Builds a runtime whose features record what happened and which get a real
 * `FeatureLifetime`, so `stats()` assertions exercise the SDK's counters rather
 * than a stub.
 */
function harness(options: {
  modules: Record<string, () => RawFeatureModule>
  loadError?: Record<string, Error>
  disposeTimeoutMs?: number
} = { modules: {} }): Harness {
  const calls: string[] = []
  const lifetimes: FeatureLifetime[] = []
  const element = document.createElement('div')
  document.body.appendChild(element)

  const loader: FeatureLoader = {
    async load(target) {
      calls.push(`load:${target.version}`)
      const error = options.loadError?.[target.version]
      if (error) throw error
      const factory = options.modules[target.version]
      if (!factory) throw new FeatureLoadError(target.id, 'fetch', `no module for ${target.version}`)
      return factory()
    },
  }

  const runtime = new FeatureRuntime({
    loader,
    disposeTimeoutMs: options.disposeTimeoutMs,
    createContext: (): FeatureContext => {
      const lifetime = createLifetime('test')
      lifetimes.push(lifetime)
      return { lifetime } as unknown as FeatureContext
    },
  })

  return { runtime, element, lifetimes, calls, loader }
}

function fakeModule(
  version: string,
  calls: string[],
  overrides: Partial<RawFeatureModule> = {},
  id = 'home',
): RawFeatureModule {
  return {
    id,
    version,
    sdk: '1',
    routes: ['/'],
    mount: vi.fn(() => {
      calls.push(`mount:${version}`)
    }),
    dispose: vi.fn(() => {
      calls.push(`dispose:${version}`)
    }),
    ...overrides,
  }
}

describe('mount / unmount', () => {
  it('mounts and reports the descriptor', async () => {
    const harnessed = harness()
    const module = fakeModule('1.0.00', harnessed.calls)
    harnessed.runtime = configured(harnessed, { '1.0.00': () => module })

    const mounted = await harnessed.runtime.mount(descriptor(), harnessed.element, {
      props: { params: {}, search: '' },
    })

    expect(mounted.module).toBe(module)
    expect(harnessed.runtime.isMounted('home')).toBe(true)
    expect(harnessed.runtime.descriptor('home')?.version).toBe('1.0.00')
  })

  it('passes the snapshot to mount', async () => {
    const harnessed = harness()
    const mount = vi.fn()
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () => fakeModule('1.0.00', harnessed.calls, { mount }),
    })

    await harnessed.runtime.mount(descriptor(), harnessed.element, { snapshot: { scroll: 42 } })

    expect(mount).toHaveBeenCalledWith(harnessed.element, expect.anything(), expect.anything(), { scroll: 42 })
  })

  it('rejects a module that does not satisfy the FeatureModule contract', async () => {
    const harnessed = harness()
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () => ({ id: 'home' }),
    })

    await expect(harnessed.runtime.mount(descriptor(), harnessed.element)).rejects.toThrow(/does not export a feature module/)
    expect(harnessed.runtime.state('home').error).toBeTruthy()
    expect(harnessed.runtime.isMounted('home')).toBe(false)
  })

  it('releases the context lifetime when mount() throws', async () => {
    const harnessed = harness()
    const mount = vi.fn(() => {
      throw new Error('render blew up')
    })
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () => fakeModule('1.0.00', harnessed.calls, { mount }),
    })

    await expect(harnessed.runtime.mount(descriptor(), harnessed.element)).rejects.toThrow('render blew up')
    // The context created for the failed mount must not leak its lifetime.
    expect(harnessed.lifetimes).toHaveLength(1)
    expect(harnessed.lifetimes[0].disposed).toBe(true)
  })
})

describe('04 §6.3 — 卸载检查：stats 归零', () => {
  it('returns every lifetime counter to zero after unmount', async () => {
    const harnessed = harness()
    const calls = harnessed.calls
    let statsDuringMount: ReturnType<FeatureRuntime['stats']> | null = null

    harnessed.runtime = configured(harnessed, {
      '1.0.00': () =>
        fakeModule('1.0.00', harnessed.calls, {
          mount: (_el, ctx) => {
            // A feature doing everything through `ctx.lifetime`, which is what
            // `03 §9` requires.
            const c = ctx as unknown as FeatureContext
            const timer = c.lifetime.setTimeout(() => {}, 10_000)
            const interval = c.lifetime.setInterval(() => {}, 10_000)
            c.lifetime.addEventListener(window, 'resize', () => {})
            c.lifetime.addEventListener(document, 'visibilitychange', () => {})
            c.lifetime.onDispose(() => {
              calls.push('dispose-1')
            })
            c.lifetime.onDispose(() => {
              calls.push('dispose-2')
            })
            c.lifetime.clearTimeout(timer)
            c.lifetime.clearInterval(interval)
          },
        }),
    })

    await harnessed.runtime.mount(descriptor(), harnessed.element)
    statsDuringMount = harnessed.runtime.stats('home')
    expect(statsDuringMount).not.toBeNull()
    expect(statsDuringMount).toMatchObject({ timeouts: 0, intervals: 0, listeners: 2, disposers: 2 })

    await harnessed.runtime.unmount('home')

    // `04 6.3` asserts the post-dispose counters, so `stats()` stays readable after
    // unmount and must report the disposed lifetime, all zeros.
    expect(harnessed.runtime.stats('home')).toMatchObject({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
    expect(harnessed.lifetimes[0].stats()).toMatchObject({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
    expect(harnessed.lifetimes[0].signal.aborted).toBe(true)
  })

  it('counts a live timer while mounted, so the check is not vacuous', async () => {
    const harnessed = harness()
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () =>
        fakeModule('1.0.00', harnessed.calls, {
          mount: (_el, ctx) => {
            const c = ctx as unknown as FeatureContext
            c.lifetime.setTimeout(() => {}, 60_000)
            c.lifetime.setInterval(() => {}, 60_000)
            c.lifetime.addEventListener(window, 'resize', () => {})
          },
        }),
    })

    await harnessed.runtime.mount(descriptor(), harnessed.element)
    expect(harnessed.runtime.stats('home')).toMatchObject({
      timeouts: 1,
      intervals: 1,
      listeners: 1,
      disposers: 0,
      disposed: false,
    })

    await harnessed.runtime.unmount('home')
    expect(harnessed.lifetimes[0].stats()).toMatchObject({ timeouts: 0, intervals: 0, listeners: 0 })
  })

  it('disposes the feature module before the context lifetime', async () => {
    const order: string[] = []
    const harnessed = harness()
    harnessed.runtime = new FeatureRuntime({
      loader: {
        async load() {
          return {
            id: 'home',
            version: '1.0.00',
            sdk: '1',
            routes: ['/'],
            mount: () => {},
            dispose: () => {
              order.push('module.dispose')
            },
          }
        },
      },
      createContext: (): FeatureContext => {
        const lifetime = createLifetime('test')
        lifetime.onDispose(() => {
          order.push('lifetime.dispose')
        })
        harnessed.lifetimes.push(lifetime)
        return { lifetime } as unknown as FeatureContext
      },
    })

    await harnessed.runtime.mount(descriptor(), harnessed.element)
    await harnessed.runtime.unmount('home')
    expect(order).toEqual(['module.dispose', 'lifetime.dispose'])
  })
})

describe('04 §6.2 — 安全点热替换', () => {
  it('runs snapshot → dispose → load → mount in that order', async () => {
    const harnessed = harness()
    const calls = harnessed.calls
    const oldModule = fakeModule('1.0.00', calls, {
      snapshot: () => {
        calls.push('snapshot:1.0.00')
        return { scroll: 100 }
      },
      dispose: () => {
        calls.push('dispose:1.0.00')
      },
      mount: () => {
        calls.push('mount:1.0.00')
      },
    })
    const newMount = vi.fn((_el, _ctx, _props, snapshot) => {
      calls.push(`mount:2.0.00:${JSON.stringify(snapshot)}`)
    })
    const newModule = fakeModule('2.0.00', calls, { mount: newMount })

    harnessed.runtime = configured(harnessed, { '1.0.00': () => oldModule, '2.0.00': () => newModule })
    await harnessed.runtime.mount(descriptor(), harnessed.element, { props: { params: {}, search: '' } })

    const result = await harnessed.runtime.swap('home', descriptor({ version: '2.0.00', entry: 'builtin:home@2' }), harnessed.element)

    expect(result.swapped).toBe(true)
    expect(result.reloaded).toBe(false)
    expect(calls).toEqual([
      'load:1.0.00',
      'mount:1.0.00',
      'snapshot:1.0.00',
      'dispose:1.0.00',
      'load:2.0.00',
      'mount:2.0.00:{"scroll":100}',
    ])
    expect(harnessed.runtime.descriptor('home')?.version).toBe('2.0.00')
  })

  it('does nothing when the version and entry are unchanged', async () => {
    const harnessed = harness()
    const calls = harnessed.calls
    harnessed.runtime = configured(harnessed, { '1.0.00': () => fakeModule('1.0.00', calls) })
    await harnessed.runtime.mount(descriptor(), harnessed.element)

    const result = await harnessed.runtime.swap('home', descriptor(), harnessed.element)
    expect(result.swapped).toBe(false)
    expect(calls).toEqual(['load:1.0.00', 'mount:1.0.00'])
  })

  it('does not touch the old version when the safe point is closed', async () => {
    const harnessed = harness()
    const calls = harnessed.calls
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () => fakeModule('1.0.00', calls),
      '2.0.00': () => fakeModule('2.0.00', calls),
    })
    await harnessed.runtime.mount(descriptor(), harnessed.element)

    const result = await harnessed.runtime.swap(
      'home',
      descriptor({ version: '2.0.00', entry: 'builtin:home@2' }),
      harnessed.element,
      { canSwap: () => false },
    )

    expect(result.swapped).toBe(false)
    // No snapshot, no dispose, no load: the swap never started.
    expect(calls).toEqual(['load:1.0.00', 'mount:1.0.00'])
    expect(harnessed.runtime.descriptor('home')?.version).toBe('1.0.00')
  })
})

describe('04 §6.2 — 新版本加载失败则回滚并还快照', () => {
  it('re-mounts the old version with its snapshot when the new load fails', async () => {
    const harnessed = harness()
    const calls = harnessed.calls
    const oldMount = vi.fn((_el, _ctx, _props, snapshot) => {
      calls.push(`mount:1.0.00:${JSON.stringify(snapshot)}`)
    })
    harnessed.runtime = configured(
      harnessed,
      {
        '1.0.00': () =>
          fakeModule('1.0.00', calls, {
            mount: oldMount,
            snapshot: () => ({ position: 7 }),
            dispose: () => calls.push('dispose:1.0.00'),
          }),
      },
      { '2.0.00': new FeatureLoadError('home', 'fetch', 'entry 404') },
    )
    await harnessed.runtime.mount(descriptor(), harnessed.element)

    const result = await harnessed.runtime.swap(
      'home',
      descriptor({ version: '2.0.00', entry: 'builtin:home@2' }),
      harnessed.element,
    )

    expect(result.swapped).toBe(false)
    expect(result.reloaded).toBe(true)
    expect(result.error?.message).toContain('entry 404')
    // The old version came back, and the snapshot travelled back with it.
    expect(calls).toEqual([
      'load:1.0.00',
      'mount:1.0.00:undefined',
      'dispose:1.0.00',
      'load:2.0.00',
      'load:1.0.00',
      'mount:1.0.00:{"position":7}',
    ])
    expect(harnessed.runtime.isMounted('home')).toBe(true)
    expect(harnessed.runtime.descriptor('home')?.version).toBe('1.0.00')
    expect(harnessed.runtime.state('home').error).toBeNull()
    expect(harnessed.runtime.state('home').lastSwapError?.message).toContain('entry 404')
  })

  it('re-mounts the old version when the new mount throws', async () => {
    const harnessed = harness()
    const calls = harnessed.calls
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () => fakeModule('1.0.00', calls, { snapshot: () => 'state' }),
      '2.0.00': () =>
        fakeModule('2.0.00', calls, {
          mount: () => {
            throw new Error('new version cannot render')
          },
        }),
    })
    await harnessed.runtime.mount(descriptor(), harnessed.element)

    const result = await harnessed.runtime.swap(
      'home',
      descriptor({ version: '2.0.00', entry: 'builtin:home@2' }),
      harnessed.element,
    )

    expect(result.reloaded).toBe(true)
    expect(harnessed.runtime.isMounted('home')).toBe(true)
    expect(harnessed.runtime.descriptor('home')?.version).toBe('1.0.00')
  })

  it('reports the failure when there is no previous version to roll back to', async () => {
    const harnessed = harness()
    harnessed.runtime = configured(harnessed, {})
    const result = await harnessed.runtime.swap('home', descriptor(), harnessed.element)
    expect(result.swapped).toBe(false)
    expect(result.reloaded).toBe(false)
    expect(result.error).toBeTruthy()
    expect(harnessed.runtime.state('home').error).toBeTruthy()
  })
})

describe('04 §6.2 — dispose 限时 5 秒', () => {
  it('defaults the budget to 5000 ms', () => {
    expect(DISPOSE_TIMEOUT_MS).toBe(5000)
  })

  it('gives up on a hanging dispose and still unmounts', async () => {
    const harnessed = harness({ modules: {}, disposeTimeoutMs: 10 })
    let resolveDispose: () => void = () => {}
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () =>
        fakeModule('1.0.00', harnessed.calls, {
          dispose: () =>
            new Promise<void>(resolve => {
              resolveDispose = resolve
            }),
        }),
    })
    await harnessed.runtime.mount(descriptor(), harnessed.element)

    // `console.error` is the documented behaviour for a timed-out dispose.
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    await harnessed.runtime.unmount('home')
    expect(spy).toHaveBeenCalled()
    expect(harnessed.runtime.isMounted('home')).toBe(false)
    expect(harnessed.lifetimes[0].stats().disposed).toBe(true)
    resolveDispose()
    spy.mockRestore()
  })
})

describe('PlaybackLock — 04 §6.2 播放锁定', () => {
  it('locks the player, extension-ass and extension-vr', () => {
    const lock = new PlaybackLock()
    for (const id of PLAYBACK_FEATURE_IDS) expect(lock.locks(id)).toBe(false)

    lock.acquire('/fonts/SourceHanSansCN-Bold.woff2')

    for (const id of PLAYBACK_FEATURE_IDS) expect(lock.locks(id)).toBe(true)
    expect(lock.locks('home')).toBe(false)
    expect(lock.locks('settings')).toBe(false)
    expect(lock.subtitleFontUrl).toBe('/fonts/SourceHanSansCN-Bold.woff2')
  })

  it('is refcounted, so one release does not unlock while another holder remains', () => {
    const lock = new PlaybackLock()
    lock.acquire('/fonts/a.woff2')
    lock.acquire('/fonts/b.woff2')
    expect(lock.holdersCount).toBe(2)

    lock.release()
    expect(lock.active).toBe(true)
    expect(lock.locks('player')).toBe(true)

    lock.release()
    expect(lock.active).toBe(false)
    expect(lock.locks('player')).toBe(false)
  })

  it('defers a swap during playback and runs it after release', async () => {
    const lock = new PlaybackLock()
    const run = vi.fn(async () => {})
    lock.acquire()

    expect(lock.defer('player', run)).toBe(true)
    expect(run).not.toHaveBeenCalled()
    expect(lock.pendingIds()).toEqual(['player'])

    lock.release()
    await Promise.resolve()
    expect(run).toHaveBeenCalledTimes(1)
    expect(lock.pendingIds()).toEqual([])
  })

  it('runs a swap immediately when the feature is not pinned', () => {
    const lock = new PlaybackLock()
    lock.acquire()
    const run = vi.fn()
    expect(lock.defer('home', run)).toBe(false)
    expect(run).toHaveBeenCalledTimes(1)
  })

  it('keeps the font URL for the playback session', () => {
    const lock = new PlaybackLock()
    lock.acquire('/fonts/custom.woff2')
    expect(lock.subtitleFontUrl).toBe('/fonts/custom.woff2')
    lock.release()
    // The URL is remembered, not cleared: a re-opened page pins the same font
    // rather than silently falling back to whatever the next version ships.
    expect(lock.subtitleFontUrl).toBe('/fonts/custom.woff2')
  })

  it('stops the playback feature from being swapped by the runtime while locked', async () => {
    const lock = new PlaybackLock()
    const harnessed = harness()
    const calls = harnessed.calls
    harnessed.runtime = configured(harnessed, {
      '1.0.00': () => fakeModule('1.0.00', calls, {}, 'player'),
      '2.0.00': () => fakeModule('2.0.00', calls, {}, 'player'),
    })
    await harnessed.runtime.mount(descriptor({ id: 'player' }), harnessed.element)

    lock.acquire()
    const result = await harnessed.runtime.swap(
      'player',
      descriptor({ id: 'player', version: '2.0.00', entry: 'builtin:player@2' }),
      harnessed.element,
      { canSwap: () => !lock.locks('player') },
    )

    expect(result.swapped).toBe(false)
    expect(harnessed.runtime.descriptor('player')?.version).toBe('1.0.00')
    expect(calls).toEqual(['load:1.0.00', 'mount:1.0.00'])

    lock.release()
    const after = await harnessed.runtime.swap(
      'player',
      descriptor({ id: 'player', version: '2.0.00', entry: 'builtin:player@2' }),
      harnessed.element,
      { canSwap: () => !lock.locks('player') },
    )
    expect(after.swapped).toBe(true)
  })
})

/**
 * Rebuilds a harness's runtime with a specific module table. The harness keeps the
 * `calls` array and the lifetimes, so a test can declare the table inline.
 */
function configured(
  harnessed: Harness,
  modules: Record<string, () => RawFeatureModule>,
  loadErrors: Record<string, Error> = {},
): FeatureRuntime {
  const loader: FeatureLoader = {
    async load(target) {
      harnessed.calls.push(`load:${target.version}`)
      const error = loadErrors[target.version]
      if (error) throw error
      const factory = modules[target.version]
      if (!factory) throw new FeatureLoadError(target.id, 'fetch', `no module for ${target.version}`)
      return factory()
    },
  }
  return new FeatureRuntime({
    loader,
    disposeTimeoutMs: 10,
    createContext: (): FeatureContext => {
      const lifetime = createLifetime('test')
      harnessed.lifetimes.push(lifetime)
      return { lifetime } as unknown as FeatureContext
    },
  })
}
