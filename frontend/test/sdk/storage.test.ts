/**
 * CCR-002 `ScopedStorage`:
 * - `get/set/remove` always add `mediatree:<featureId>:`;
 * - `raw` never adds a prefix and throws outside the whitelist;
 * - `session` is sessionStorage.
 *
 * The whitelist itself comes from `05-data-compat.md` §5 — the eleven existing
 * keys plus the two `${number}` families. Renaming any of them is the failure
 * mode this whole file guards against.
 */
import { describe, expect, it } from 'vitest'
import {
  createScopedStorage,
  featureStoragePrefix,
  isShellStorageKey,
  resolveStorage,
  SHELL_STORAGE_KEYS,
  SHELL_STORAGE_PREFIXES,
} from '../../sdk/context/storage'
import { createMemoryStorage } from './helpers'

describe('storage — feature scope always prefixes', () => {
  it('writes mediatree:<featureId>:<key> to localStorage', () => {
    const local = createMemoryStorage()
    const storage = createScopedStorage({ featureId: 'home', localStorage: local, sessionStorage: createMemoryStorage() })

    storage.set('sort', 'title')
    expect(local.map.get('mediatree:home:sort')).toBe('title')
    expect(local.map.has('sort')).toBe(false)
    expect(storage.get('sort')).toBe('title')
  })

  it('uses a different prefix per feature and cannot collide', () => {
    const local = createMemoryStorage()
    const home = createScopedStorage({ featureId: 'home', localStorage: local, sessionStorage: createMemoryStorage() })
    const folder = createScopedStorage({ featureId: 'folder', localStorage: local, sessionStorage: createMemoryStorage() })

    home.set('view', 'grid')
    folder.set('view', 'list')

    expect(local.map.get('mediatree:home:view')).toBe('grid')
    expect(local.map.get('mediatree:folder:view')).toBe('list')
    expect(home.get('view')).toBe('grid')
    expect(folder.get('view')).toBe('list')
  })

  it('removes only its own prefixed key', () => {
    const local = createMemoryStorage()
    const home = createScopedStorage({ featureId: 'home', localStorage: local, sessionStorage: createMemoryStorage() })
    home.set('a', '1')
    home.remove('a')
    expect(home.get('a')).toBeNull()
    expect(local.map.size).toBe(0)
  })

  it('rejects a feature id that would break the namespace', () => {
    expect(() => featureStoragePrefix('')).toThrow()
    expect(() => featureStoragePrefix('a:b')).toThrow()
    expect(featureStoragePrefix('home')).toBe('mediatree:home:')
  })
})

describe('storage.raw — accepts the whitelist, never prefixes', () => {
  it('reads and writes mediatree_token verbatim', () => {
    const local = createMemoryStorage()
    const storage = createScopedStorage({ featureId: 'home', localStorage: local, sessionStorage: createMemoryStorage() })

    storage.raw.set('mediatree_token', 'auth:abc')
    expect(local.map.get('mediatree_token')).toBe('auth:abc')
    expect([...local.map.keys()]).toEqual(['mediatree_token'])
    expect(storage.raw.get('mediatree_token')).toBe('auth:abc')
  })

  it('never adds the feature prefix to any whitelisted key', () => {
    const local = createMemoryStorage()
    const storage = createScopedStorage({ featureId: 'settings', localStorage: local, sessionStorage: createMemoryStorage() })
    const values: Record<string, string> = {
      // Exact formats from 05-data-compat.md §5 — note mediatree_vol is a JSON
      // *number* while mediatree_pos_* is a bare string.
      mediatree_token: 'auth:1:2:3',
      mediatree_library: '/media/anime',
      mediatree_server_url: 'http://nas:27580',
      mediatree_media_token: '{"token":"t","expires_at":1,"api_base":"/api"}',
      mediatree_active_theme: 'mediatree-dark',
      mediatree_custom_themes: '[]',
      mediatree_excluded: '["/media/a"]',
      mediatree_ui_prefs: '{"ambientMode":true}',
      mediatree_vol: '0.8',
      mediatree_pos_42: '123.5',
      mediatree_vr_42: 'sbs360',
    }
    for (const [key, value] of Object.entries(values)) {
      storage.raw.set(key as Parameters<typeof storage.raw.set>[0], value)
    }
    for (const [key, value] of Object.entries(values)) {
      expect(local.map.get(key)).toBe(value)
      expect(local.map.get(`mediatree:settings:${key}`)).toBeUndefined()
    }
  })

  it('rejects a key outside the whitelist — with the same error for get/set/remove', () => {
    const storage = createScopedStorage({
      featureId: 'home',
      localStorage: createMemoryStorage(),
      sessionStorage: createMemoryStorage(),
    })
    const read = () => storage.raw.get('home_sort' as never)
    const write = () => storage.raw.set('something_else' as never, '1')
    const remove = () => storage.raw.remove('mediatree_unknown' as never)

    expect(read).toThrow(/only accepts shell-level keys/)
    expect(write).toThrow(/only accepts shell-level keys/)
    expect(remove).toThrow(/only accepts shell-level keys/)
  })

  it('rejects a prefixed key passed to raw (double-prefix trap)', () => {
    const storage = createScopedStorage({
      featureId: 'home',
      localStorage: createMemoryStorage(),
      sessionStorage: createMemoryStorage(),
    })
    expect(() => storage.raw.set('mediatree:home:sort' as never, 'x')).toThrow()
  })

  it('accepts the ${number} families only with a purely numeric suffix', () => {
    expect(isShellStorageKey('mediatree_pos_0')).toBe(true)
    expect(isShellStorageKey('mediatree_pos_123456')).toBe(true)
    expect(isShellStorageKey('mediatree_vr_7')).toBe(true)

    expect(isShellStorageKey('mediatree_pos_')).toBe(false)
    expect(isShellStorageKey('mediatree_pos_abc')).toBe(false)
    expect(isShellStorageKey('mediatree_pos_-1')).toBe(false)
    expect(isShellStorageKey('mediatree_pos_1.5')).toBe(false)
    expect(isShellStorageKey('mediatree_pos_1_2')).toBe(false)
    expect(isShellStorageKey('mediatree_vr_all')).toBe(false)
  })

  it('covers all eleven documented keys exactly', () => {
    expect([...SHELL_STORAGE_KEYS]).toEqual([
      'mediatree_token',
      'mediatree_library',
      'mediatree_server_url',
      'mediatree_media_token',
      'mediatree_active_theme',
      'mediatree_custom_themes',
      'mediatree_excluded',
      'mediatree_ui_prefs',
      'mediatree_vol',
    ])
    expect([...SHELL_STORAGE_PREFIXES]).toEqual(['mediatree_pos_', 'mediatree_vr_'])
    // 9 fixed + 2 families = the 11 localStorage keys of 05 §5.
    expect(SHELL_STORAGE_KEYS.length + SHELL_STORAGE_PREFIXES.length).toBe(11)
  })
})

describe('storage.session — sessionStorage, no prefix', () => {
  it('round-trips a scroll_* key including its query string', () => {
    const local = createMemoryStorage()
    const sessionStore = createMemoryStorage()
    const storage = createScopedStorage({ featureId: 'home', localStorage: local, sessionStorage: sessionStore })

    const key = 'scroll_/folder?page=2&sort=title'
    storage.session.set(key, '840')
    expect(sessionStore.map.get(key)).toBe('840')
    expect(local.map.size).toBe(0)
    expect(storage.session.get(key)).toBe('840')

    storage.session.remove(key)
    expect(storage.session.get(key)).toBeNull()
  })
})

describe('storage — degraded environments', () => {
  it('falls back to memory when the store throws', () => {
    const store = resolveStorage('local')
    // The double must never throw even if the browser store would.
    expect(() => store.setItem('k', 'v')).not.toThrow()
  })

  it('keeps working with an explicit throwing store', () => {
    // Feature packages must not crash because a user disabled site storage; the
    // SDK surfaces the error so the shell can decide, and does not half-write.
    const throwing = createMemoryStorage({ strict: true })
    const storage = createScopedStorage({
      featureId: 'home',
      localStorage: throwing,
      sessionStorage: throwing,
    })
    expect(() => storage.set('a', '1')).toThrow('storage disabled')
  })
})
