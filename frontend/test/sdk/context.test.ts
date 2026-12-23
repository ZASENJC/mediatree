/**
 * Whole-context wiring: `FeatureContext` assembly, event-driven cache
 * invalidation, and the teardown guarantees F6 depends on.
 */
import { describe, expect, it, vi } from 'vitest'
import { createFeatureContext, defineFeature, SDK_CONTRACT_VERSION } from '../../sdk/context/createFeatureContext'
import { createLifetime } from '../../sdk/context/lifetime'
import { createEventBus } from '../../sdk/context/navigation'
import { createMemoryStorage, createNavigation, createSession, makeContext } from './helpers'

describe('FeatureContext — shape from 03-contracts.md §9', () => {
  it('exposes every contract member, including the CCR additions', () => {
    const { context } = makeContext()
    for (const key of [
      'api',
      'media',
      'session',
      'navigate',
      'locationState',
      'onNavigate',
      'events',
      'ui',
      'theme',
      'storage',
      'lifetime',
      'host',
    ]) {
      expect(context).toHaveProperty(key)
    }
    expect(context.storage).toHaveProperty('raw')
    expect(context.storage).toHaveProperty('session')
    expect(context.lifetime.signal).toBeInstanceOf(AbortSignal)
  })

  it('targets contract version 1.0.0 by default', () => {
    const { context } = makeContext()
    expect(SDK_CONTRACT_VERSION).toBe('1.0.0')
    expect(context.api.scope.contractVersion).toBe('1.0.0')
  })

  it('derives the cache scope from the live session', () => {
    const { context, session } = makeContext()
    expect(context.api.scope).toMatchObject({
      serverUrl: 'https://s1',
      activeLibrary: '/lib/a',
      featureId: 'home',
      contractVersion: '1.0.0',
    })
    session.setActiveLibrary('/lib/b')
    expect(context.api.scope.activeLibrary).toBe('/lib/b')
  })

  it('lets a feature read and write its own storage but not shell keys', () => {
    const { context, local } = makeContext({ featureId: 'browse' })
    context.storage.set('tab', 'seasonal')
    expect(local.map.get('mediatree:browse:tab')).toBe('seasonal')
    context.storage.raw.set('mediatree_vol', '0.5')
    expect(local.map.get('mediatree_vol')).toBe('0.5')
    expect(() => context.storage.raw.set('nope' as never, '1')).toThrow()
  })

  it('navigates and reports location state (CCR-001)', () => {
    const { context } = makeContext()
    context.navigate('/folder', { state: { folderTransition: 'forward' } })
    expect(context.locationState<{ folderTransition: string }>()).toEqual({ folderTransition: 'forward' })
  })
})

describe('FeatureContext — session change clears the cache', () => {
  it('clears on token change, server change and library change', async () => {
    const { context, session, calls } = makeContext()
    await context.api.get('/movies')
    expect(context.api.stats().cached).toBe(1)

    session.setActiveLibrary('/lib/b')
    expect(context.api.stats().cached).toBe(0)

    await context.api.get('/movies')
    session.setServerUrl('https://s2')
    expect(context.api.stats().cached).toBe(0)

    await context.api.get('/movies')
    session.setToken('tok-c')
    expect(context.api.stats().cached).toBe(0)

    await context.api.get('/movies')
    expect(calls.length).toBe(4)
  })

  it('unsubscribes from the session on dispose (no leaked shell handler, S2)', async () => {
    const { context, session } = makeContext()
    // Two subscriptions, both owned by the SDK: the api client (clear the cache)
    // and the media service (drop the media token). The pre-SDK code leaked the
    // media one forever (`api/mediaUrls.ts:106`).
    expect(session.listenerCount()).toBe(2)
    await context.lifetime.dispose()
    expect(session.listenerCount()).toBe(0)
  })
})

describe('FeatureContext — events with invalidate tags', () => {
  it('drops only the tagged cache entries', async () => {
    const { context } = makeContext()
    await context.api.get('/movies?media_root=/m1', { tags: ['movies:/m1'] })
    await context.api.get('/movies?media_root=/m2', { tags: ['movies:/m2'] })
    expect(context.api.stats().cached).toBe(2)

    context.events.emit({ type: 'library.settings_changed', invalidate: ['movies:/m1'] })
    expect(context.api.stats().cached).toBe(1)
  })

  it('delivers events to subscribers and unsubscribes', () => {
    const { context } = makeContext()
    const cb = vi.fn()
    const unsubscribe = context.events.on('scan.completed', cb)

    context.events.emit({ type: 'scan.completed', data: { total: 10 } })
    expect(cb).toHaveBeenCalledWith({ type: 'scan.completed', data: { total: 10 } })

    unsubscribe()
    context.events.emit({ type: 'scan.completed', data: { total: 11 } })
    expect(cb).toHaveBeenCalledOnce()
  })

  it('an event without tags does not touch the cache', async () => {
    const { context } = makeContext()
    await context.api.get('/movies', { tags: ['movies'] })
    context.events.emit({ type: 'module.state_changed' })
    expect(context.api.stats().cached).toBe(1)
  })

  it('a throwing handler does not stop the others', () => {
    const { bus } = createEventBus()
    const error = vi.spyOn(console, 'error').mockImplementation(() => {})
    const second = vi.fn()
    bus.on('x', () => {
      throw new Error('bad handler')
    })
    bus.on('x', second)
    expect(() => bus.emit({ type: 'x' })).not.toThrow()
    expect(second).toHaveBeenCalledOnce()
    expect(error).toHaveBeenCalled()
  })
})

describe('FeatureContext — dispose leaves nothing behind', () => {
  it('clears timers, listeners, disposers and the request signal together', async () => {
    const lifetime = createLifetime('player')
    const navigation = createNavigation()
    const context = createFeatureContext({
      featureId: 'player',
      lifetime,
      session: createSession({ token: 't', activeLibrary: '', serverUrl: 'https://s1' }),
      navigation: navigation.adapter,
      storage: { localStorage: createMemoryStorage(), sessionStorage: createMemoryStorage() },
      fetchImpl: (async () => new Response('{}', { status: 200 })) as unknown as typeof fetch,
      apiBase: () => 'https://s1/api',
    })

    const target = new EventTarget()
    context.lifetime.setTimeout(() => {}, 10_000)
    context.lifetime.setInterval(() => {}, 10_000)
    context.lifetime.addEventListener(target, 'resize', () => {})
    context.lifetime.onDispose(() => {})

    expect(context.lifetime.stats()).toEqual({
      timeouts: 1,
      intervals: 1,
      listeners: 1,
      // api client + media service session subscriptions, plus the one above.
      disposers: 3,
      disposed: false,
    })

    await context.lifetime.dispose()

    expect(context.lifetime.stats()).toEqual({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
    expect(context.lifetime.signal.aborted).toBe(true)
  })

  it('drops onNavigate subscriptions registered through the context', async () => {
    const { context, navigation } = makeContext()
    const cb = vi.fn()
    context.onNavigate(cb)
    expect(navigation.listenerCount()).toBe(1)
    // The contract has no "auto-unsubscribe onDispose" for onNavigate yet; F3
    // wraps it. What F2 must guarantee is that the manual unsubscribe works and
    // that nothing in the SDK holds the callback afterwards.
    const unsubscribe = context.onNavigate(() => {})
    expect(navigation.listenerCount()).toBe(2)
    unsubscribe()
    expect(navigation.listenerCount()).toBe(1)
  })
})

describe('defineFeature — §9 identity helper', () => {
  const module = {
    id: 'home',
    version: '1.2.00',
    sdk: '1' as const,
    routes: ['/'],
    mount: () => {},
    dispose: () => {},
  }

  it('returns the module with sdk=1', () => {
    const defined = defineFeature(module)
    expect(defined.sdk).toBe('1')
    expect(defined.id).toBe('home')
  })

  it('rejects an incomplete module', () => {
    expect(() => defineFeature({ ...module, id: '' })).toThrow(/module.id/)
    expect(() => defineFeature({ ...module, version: '' })).toThrow(/module.version/)
    expect(() => defineFeature({ ...module, routes: [] })).toThrow(/routes/)
    expect(() => defineFeature({ ...module, mount: undefined as never })).toThrow(/mount/)
    expect(() => defineFeature({ ...module, dispose: undefined as never })).toThrow(/dispose/)
  })
})
