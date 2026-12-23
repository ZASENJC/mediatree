/**
 * The load-bearing F2 tests for `03-contracts.md` §9:
 *
 * 1. the cache key isolates **server**, **token** and **library** independently;
 * 2. identical in-flight keys collapse into one request (single-flight);
 * 3. `session.onChange` clears the whole cache;
 * 4. tagged events invalidate only their tags;
 * 5. every request carries `ctx.lifetime.signal` — and aborts with it.
 *
 * Plus the two cache-correctness traps the old `cache.ts` had: a cached `null`
 * was indistinguishable from a miss, and a non-GET response could alias a GET.
 */
import { describe, expect, it, vi } from 'vitest'
import { createApiClient } from '../../sdk/context/apiClient'
import { ScopedApiCache } from '../../sdk/context/apiCache'
import { createLifetime } from '../../sdk/context/lifetime'
import { tokenFingerprint } from '../../sdk/context/sha256'
import { createSession, createMockFetch } from './helpers'

function makeClient(overrides: {
  session?: ReturnType<typeof createSession>
  lifetime?: ReturnType<typeof createLifetime>
  featureId?: string
  contractVersion?: string
  latency?: number
  fetchImpl?: typeof fetch
} = {}) {
  const session = overrides.session ?? createSession({ token: 'tok-a', activeLibrary: '/lib/a', serverUrl: 'https://s1' })
  const lifetime = overrides.lifetime ?? createLifetime('test')
  const mock = overrides.fetchImpl ? null : createMockFetch({ latency: overrides.latency })
  const fetcher = overrides.fetchImpl ?? mock!.fetchImpl
  const api = createApiClient({
    featureId: overrides.featureId ?? 'home',
    contractVersion: overrides.contractVersion ?? '1.0.0',
    session,
    signal: lifetime.signal,
    fetchImpl: fetcher,
    apiBase: () => 'https://s1/api',
  })
  return { api, session, lifetime, calls: mock?.calls ?? [] }
}

describe('api cache — three independent isolation dimensions', () => {
  it('serves from cache for the same scope and url', async () => {
    const { api, calls } = makeClient()
    await api.get('/movies')
    await api.get('/movies')
    expect(calls).toHaveLength(1)
    expect(api.stats().cached).toBe(1)
  })

  it('isolates by serverUrl', async () => {
    const session = createSession({ token: 'tok-a', activeLibrary: '/lib/a', serverUrl: 'https://s1' })
    const mock = createMockFetch()
    let base = 'https://s1/api'
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session,
      signal: new AbortController().signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => base,
    })

    await api.get('/movies')
    base = 'https://s2/api'
    session.setServerUrl('https://s2')
    await api.get('/movies')

    expect(mock.calls).toHaveLength(2)
    expect(mock.calls[0].url).toBe('https://s1/api/movies')
    expect(mock.calls[1].url).toBe('https://s2/api/movies')
  })

  it('isolates by token (same server, different account)', async () => {
    const session = createSession({ token: 'tok-a', activeLibrary: '/lib/a', serverUrl: 'https://s1' })
    const mock = createMockFetch()
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session,
      signal: new AbortController().signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })

    await api.get('/movies')
    session.setToken('tok-b')
    await api.get('/movies')

    expect(mock.calls).toHaveLength(2)
    expect((mock.calls[0].init.headers as Record<string, string>).Authorization).toBe('Bearer tok-a')
    expect((mock.calls[1].init.headers as Record<string, string>).Authorization).toBe('Bearer tok-b')
  })

  it('isolates by activeLibrary', async () => {
    const session = createSession({ token: 'tok-a', activeLibrary: '/lib/a', serverUrl: 'https://s1' })
    const mock = createMockFetch()
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session,
      signal: new AbortController().signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })

    await api.get('/movies?media_root=/lib/a')
    session.setActiveLibrary('/lib/b')
    await api.get('/movies?media_root=/lib/b')

    expect(mock.calls).toHaveLength(2)
  })

  it('isolates by featureId and contractVersion', async () => {
    const session = createSession({ token: 'tok-a', activeLibrary: '', serverUrl: 'https://s1' })
    const mock = createMockFetch()
    const legacy = '1.0.0'
    const make = (featureId: string, contractVersion: string) =>
      createApiClient({
        featureId,
        contractVersion,
        session,
        signal: new AbortController().signal,
        fetchImpl: mock.fetchImpl,
        apiBase: () => 'https://s1/api',
      })

    await make('home', legacy).get('/movies')
    await make('folder', legacy).get('/movies')
    await make('home', '1.1.0').get('/movies')

    expect(mock.calls).toHaveLength(3)
  })

  it('builds the documented key string, so a Rust-side reader can reproduce it', () => {
    const { api } = makeClient()
    // sha256('tok-a')[:8]
    expect(tokenFingerprint('tok-a')).toBe('4f66a428')
    expect(api.cacheKey('/movies?limit=5')).toBe(
      'https://s1 | 4f66a428 | /lib/a | home | 1.0.0 | /movies?limit=5',
    )
  })
})

describe('api cache — single flight', () => {
  it('merges concurrent requests with the same key into one fetch', async () => {
    const { api, calls } = makeClient({ latency: 25 })
    const results = await Promise.all([api.get('/movies'), api.get('/movies'), api.get('/movies')])
    expect(calls).toHaveLength(1)
    expect(results[0]).toEqual(results[1])
    expect(results[0]).toEqual(results[2])
    expect(api.stats().inflight).toBe(0)
  })

  it('does not merge across scopes', async () => {
    const session = createSession({ token: 'tok-a', activeLibrary: '/lib/a', serverUrl: 'https://s1' })
    const mock = createMockFetch({ latency: 10 })
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session,
      signal: new AbortController().signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })

    const first = api.get('/movies')
    session.setActiveLibrary('/lib/b')
    const second = api.get('/movies')
    await Promise.all([first, second])

    expect(mock.calls).toHaveLength(2)
  })

  it('a failed request does not poison the registry', async () => {
    let attempt = 0
    const fetchImpl = (async () => {
      attempt++
      if (attempt === 1) {
        return new Response(JSON.stringify({ detail: 'nope' }), { status: 500 })
      }
      return new Response(JSON.stringify({ ok: true }), { status: 200 })
    }) as unknown as typeof fetch

    const { api } = makeClient({ fetchImpl })
    await expect(api.get('/movies')).rejects.toThrow('nope')
    expect(api.stats().inflight).toBe(0)
    await expect(api.get('/movies')).resolves.toEqual({ ok: true })
  })
})

describe('api cache — session.onChange clears everything', () => {
  it('drops cached entries so the next read hits the network', async () => {
    const { api, session, calls } = makeClient()
    await api.get('/movies')
    expect(api.stats().cached).toBe(1)

    session.notifyChange()
    expect(api.stats().cached).toBe(0)

    await api.get('/movies')
    expect(calls).toHaveLength(2)
  })

  it('clears when the token is removed (logout)', async () => {
    const { api, session } = makeClient()
    await api.get('/movies')
    session.setToken('')
    expect(api.stats().cached).toBe(0)
  })
})

describe('api cache — tag invalidation', () => {
  it('drops only the entries carrying the tag', async () => {
    const { api, calls } = makeClient()
    await api.get('/movies?media_root=/m1', { tags: ['movies:/m1'] })
    await api.get('/movies?media_root=/m2', { tags: ['movies:/m2'] })
    await api.get('/config', { tags: ['config'] })
    expect(api.stats().cached).toBe(3)

    api.invalidate('movies:/m1')
    expect(api.stats().cached).toBe(2)
    // /m2 and /config still served from cache
    await api.get('/movies?media_root=/m2', { tags: ['movies:/m2'] })
    await api.get('/config', { tags: ['config'] })
    expect(calls).toHaveLength(3)

    // /m1 re-fetched
    await api.get('/movies?media_root=/m1', { tags: ['movies:/m1'] })
    expect(calls).toHaveLength(4)
  })

  it('accepts an array of tags', async () => {
    const { api } = makeClient()
    await api.get('/a', { tags: ['x'] })
    await api.get('/b', { tags: ['y'] })
    api.invalidate(['x', 'y'])
    expect(api.stats().cached).toBe(0)
  })
})

describe('api cache — correctness traps from the old cache.ts', () => {
  it('treats a cached null as a hit, not a miss', async () => {
    let served = 0
    const { api } = makeClient({
      fetchImpl: (async () => {
        served++
        return new Response('null', { status: 200 })
      }) as unknown as typeof fetch,
    })
    expect(await api.get('/maybe')).toBeNull()
    expect(await api.get('/maybe')).toBeNull()
    expect(served).toBe(1)
    expect(api.stats().cached).toBe(1)
  })

  it('does not let a POST response alias a GET of the same path', async () => {
    const mock = createMockFetch()
    const { api } = makeClient({ fetchImpl: mock.fetchImpl })
    await api.get('/scan')
    await api.post('/scan', undefined, { cache: true })
    expect(mock.calls).toHaveLength(2)
  })

  it('expires entries after the TTL', () => {
    let now = 0
    const cache = new ScopedApiCache({ ttlMs: 100, now: () => now })
    cache.set('k', { v: 1 })
    now = 99
    expect(cache.get('k')).toEqual({ hit: true, value: { v: 1 } })
    now = 101
    expect(cache.get('k')).toEqual({ hit: false })
  })
})

describe('api — every request binds ctx.lifetime.signal', () => {
  it('passes the lifetime signal to fetch', async () => {
    const { api, calls } = makeClient()
    await api.get('/movies')
    expect(calls[0].init.signal).toBeDefined()
    expect(calls[0].init.signal!.aborted).toBe(false)
  })

  it('rejects and aborts when the lifetime is disposed mid-flight', async () => {
    const lifetime = createLifetime('test')
    const mock = createMockFetch({ latency: 50 })
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session: createSession({ token: 't', activeLibrary: '', serverUrl: 'https://s1' }),
      signal: lifetime.signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })

    const pending = api.get('/movies').catch(error => error)
    await lifetime.dispose()
    const error = await pending
    expect((error as Error).name).toBe('AbortError')
    expect(mock.calls[0].init.signal!.aborted).toBe(true)
  })

  it('does not even start a request after dispose', async () => {
    const lifetime = createLifetime('test')
    const mock = createMockFetch()
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session: createSession({ token: 't', activeLibrary: '', serverUrl: 'https://s1' }),
      signal: lifetime.signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })
    await lifetime.dispose()
    await expect(api.get('/movies')).rejects.toMatchObject({ name: 'AbortError' })
    expect(mock.calls).toHaveLength(0)
  })

  it('combines the lifetime signal with a caller signal', async () => {
    const lifetime = createLifetime('test')
    const caller = new AbortController()
    const mock = createMockFetch({ latency: 30 })
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session: createSession({ token: 't', activeLibrary: '', serverUrl: 'https://s1' }),
      signal: lifetime.signal,
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })

    const pending = api.get('/subtitle-tracks/1', { signal: caller.signal }).catch(e => e)
    caller.abort()
    const error = await pending
    expect((error as Error).name).toBe('AbortError')
    expect(mock.calls[0].init.signal!.aborted).toBe(true)
    expect(lifetime.signal.aborted).toBe(false)
  })
})

describe('api — auth and error envelope', () => {
  it('sends the bearer token and omits it for public endpoints', async () => {
    const mock = createMockFetch()
    const { api } = makeClient({ fetchImpl: mock.fetchImpl })
    await api.get('/movies')
    await api.get('/auth/status', { skipAuth: true })
    expect((mock.calls[0].init.headers as Record<string, string>).Authorization).toBe('Bearer tok-a')
    expect((mock.calls[1].init.headers as Record<string, string>).Authorization).toBeUndefined()
  })

  it('serialises a JSON body and sets Content-Type', async () => {
    const mock = createMockFetch()
    const { api } = makeClient({ fetchImpl: mock.fetchImpl })
    await api.post('/progress/1', { position: 10 })
    expect((mock.calls[0].init.headers as Record<string, string>)['Content-Type']).toBe('application/json')
    expect(mock.calls[0].init.body).toBe('{"position":10}')
  })

  it('uses the FastAPI `detail` string as the error message', async () => {
    const fetchImpl = (async () =>
      new Response(JSON.stringify({ detail: '媒体库不存在' }), { status: 404 })) as unknown as typeof fetch
    const { api } = makeClient({ fetchImpl })
    await expect(api.get('/movies')).rejects.toThrow('媒体库不存在')
  })

  it('calls onUnauthorized on 401 and throws Unauthorized', async () => {
    const onUnauthorized = vi.fn()
    const api = createApiClient({
      featureId: 'home',
      contractVersion: '1.0.0',
      session: createSession({ token: 't', activeLibrary: '', serverUrl: 'https://s1' }),
      signal: new AbortController().signal,
      fetchImpl: (async () => new Response('{}', { status: 401 })) as unknown as typeof fetch,
      apiBase: () => 'https://s1/api',
      onUnauthorized,
    })
    await expect(api.get('/movies')).rejects.toThrow('Unauthorized')
    expect(onUnauthorized).toHaveBeenCalledOnce()
  })
})
