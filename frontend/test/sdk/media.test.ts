/**
 * `ctx.media` — DIFF-003 (download token) plus the two data-compat traps from
 * `05-data-compat.md` §5:
 *
 * - `mediatree_media_token` is JSON `{token, expires_at, api_base}` and
 *   `api_base` must be re-compared on **every** read (do not "optimise" it away);
 * - `ensureToken` keeps the single-flight of the old `mediaTokenPromise`, so N
 *   feature packages asking at once produce one `POST /api/media-token`.
 */
import { describe, expect, it, vi } from 'vitest'
import { createMediaService, readMediaTokenRecord } from '../../sdk/context/media'
import { createMemoryStorage, createSession } from './helpers'

function makeService(overrides: {
  storage?: ReturnType<typeof createMemoryStorage>
  apiBase?: string
  now?: number
  post?: (url: string, body?: unknown) => Promise<unknown>
} = {}) {
  const storage = overrides.storage ?? createMemoryStorage()
  const session = createSession({ token: 'tok', activeLibrary: '', serverUrl: 'https://s1' })
  const posts: Array<{ url: string; body?: unknown }> = []
  const post = vi.fn(async (url: string, body?: unknown) => {
    posts.push({ url, body })
    if (overrides.post) return overrides.post(url, body)
    return { token: `media-${posts.length}`, expires_at: (overrides.now ?? 1_700_000_000) + 3600 }
  })

  const media = createMediaService({
    session,
    apiBase: () => overrides.apiBase ?? 'https://s1/api',
    post: post as never,
    storage,
    now: () => overrides.now ?? 1_700_000_000,
    location: { origin: 'https://s1' },
  })
  return { media, storage, session, post, posts }
}

describe('media.ensureToken — single flight', () => {
  it('mints one token for concurrent callers', async () => {
    const { media, post } = makeService()
    const tokens = await Promise.all([media.ensureToken(), media.ensureToken(), media.ensureToken()])
    expect(post).toHaveBeenCalledOnce()
    expect(tokens).toEqual(['media-1', 'media-1', 'media-1'])
  })

  it('reuses the stored token on a later call', async () => {
    const { media, post } = makeService()
    await media.ensureToken()
    await media.ensureToken()
    expect(post).toHaveBeenCalledOnce()
  })

  it('force bypasses the cached token', async () => {
    const { media, post } = makeService()
    await media.ensureToken()
    await media.ensureToken(true)
    expect(post).toHaveBeenCalledTimes(2)
  })

  it('stores the exact JSON shape the pre-SDK code reads', async () => {
    const { media, storage } = makeService()
    await media.ensureToken()
    const raw = storage.map.get('mediatree_media_token')!
    expect(JSON.parse(raw)).toEqual({
      token: 'media-1',
      expires_at: 1_700_000_000 + 3600,
      api_base: 'https://s1/api',
    })
    expect(Object.keys(JSON.parse(raw))).toEqual(['token', 'expires_at', 'api_base'])
  })
})

describe('media token — api_base is compared on every read', () => {
  const now = 1_700_000_000

  it('accepts a token minted for the current api base', () => {
    const record = readMediaTokenRecord(
      JSON.stringify({ token: 't', expires_at: now + 3600, api_base: 'https://s1/api' }),
      'https://s1/api',
      now,
    )
    expect(record?.token).toBe('t')
  })

  it('rejects a token minted for another server', () => {
    expect(
      readMediaTokenRecord(
        JSON.stringify({ token: 't', expires_at: now + 3600, api_base: 'https://s2/api' }),
        'https://s1/api',
        now,
      ),
    ).toBeNull()
  })

  it('rejects an expiring token (60 s margin)', () => {
    expect(
      readMediaTokenRecord(
        JSON.stringify({ token: 't', expires_at: now + 60, api_base: 'https://s1/api' }),
        'https://s1/api',
        now,
      ),
    ).toBeNull()
    expect(
      readMediaTokenRecord(
        JSON.stringify({ token: 't', expires_at: now + 61, api_base: 'https://s1/api' }),
        'https://s1/api',
        now,
      ),
    ).not.toBeNull()
  })

  it('rejects malformed JSON and missing fields', () => {
    expect(readMediaTokenRecord('not json', 'https://s1/api', now)).toBeNull()
    expect(readMediaTokenRecord('{"token":"t"}', 'https://s1/api', now)).toBeNull()
    expect(readMediaTokenRecord(null, 'https://s1/api', now)).toBeNull()
  })

  it('actively clears the stored token when api_base no longer matches', async () => {
    const storage = createMemoryStorage()
    storage.setItem(
      'mediatree_media_token',
      JSON.stringify({ token: 'stale', expires_at: now + 3600, api_base: 'https://s2/api' }),
    )
    const { media } = makeService({ storage })
    const token = await media.ensureToken()
    // A new token was minted and the stale one is gone.
    expect(token).toBe('media-1')
    expect(JSON.parse(storage.map.get('mediatree_media_token')!).api_base).toBe('https://s1/api')
  })

  it('clears the token when the session changes', async () => {
    const storage = createMemoryStorage()
    const { media, session } = makeService({ storage })
    await media.ensureToken()
    expect(storage.map.has('mediatree_media_token')).toBe(true)

    session.setToken('different-user')
    expect(storage.map.has('mediatree_media_token')).toBe(false)
  })
})

describe('media.resolve — only media paths get the token', () => {
  it('appends ?token= to media routes', async () => {
    const { media } = makeService()
    await media.ensureToken()
    expect(media.resolve('/api/stream/7')).toBe('https://s1/api/stream/7?token=media-1')
    expect(media.resolve('/api/cover/7')).toBe('https://s1/api/cover/7?token=media-1')
  })

  it('leaves non-media routes and absolute URLs alone', async () => {
    const { media } = makeService()
    await media.ensureToken()
    expect(media.resolve('/api/movies')).toBe('https://s1/api/movies')
    expect(media.resolve('https://cdn.example/x.jpg')).toBe('https://cdn.example/x.jpg')
    expect(media.resolve('blob:abc')).toBe('blob:abc')
  })

  it('does not double-append a token', async () => {
    const { media } = makeService()
    await media.ensureToken()
    const once = media.resolve('/api/stream/7')
    expect(media.resolve(once)).toBe(once)
  })
})

describe('media.downloadUrl — DIFF-003', () => {
  it('exchanges the session for a download token and appends ?dl=', async () => {
    const { media, posts } = makeService({
      post: async () => ({ token: 'dl-token', expires_at: 1_700_000_060 }),
    })
    const url = await media.downloadUrl('/backup?backup_type=full')

    expect(posts[0].url).toBe('/download-token')
    expect(posts[0].body).toEqual({ method: 'GET', path: '/api/backup?backup_type=full' })
    expect(url).toBe('https://s1/api/backup?backup_type=full&dl=dl-token')
  })

  it('sends the method the gateway will validate against', async () => {
    const { media, posts } = makeService({ post: async () => ({ token: 'x', expires_at: 1 }) })
    await media.downloadUrl('/api/backup', { method: 'post' })
    expect(posts[0].body).toEqual({ method: 'POST', path: '/api/backup' })
  })

  it('uses & when the path already has a query string', async () => {
    const { media } = makeService({ post: async () => ({ token: 'x', expires_at: 1 }) })
    const url = await media.downloadUrl('/backup?backup_type=core')
    expect(url).toBe('https://s1/api/backup?backup_type=core&dl=x')
  })

  it('uses ? when the path has no query string', async () => {
    const { media } = makeService({ post: async () => ({ token: 'x', expires_at: 1 }) })
    expect(await media.downloadUrl('/backup')).toBe('https://s1/api/backup?dl=x')
  })

  it('url-encodes the token', async () => {
    const { media } = makeService({ post: async () => ({ token: 'a+b/c=', expires_at: 1 }) })
    const url = await media.downloadUrl('/backup')
    expect(url).toBe('https://s1/api/backup?dl=a%2Bb%2Fc%3D')
  })

  it('accepts a /api-prefixed path without doubling the prefix', async () => {
    const { media, posts } = makeService({ post: async () => ({ token: 'x', expires_at: 1 }) })
    const url = await media.downloadUrl('/api/backup?backup_type=full')
    expect(posts[0].body).toEqual({ method: 'GET', path: '/api/backup?backup_type=full' })
    expect(url).toBe('https://s1/api/backup?backup_type=full&dl=x')
  })
})
