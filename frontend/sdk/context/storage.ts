import type { ScopedStorage, ShellStorageKey } from './types'

/**
 * Fixed part of the shell-level whitelist (`05-data-compat.md` §5). These keys
 * must never be renamed and never get a prefix.
 */
export const SHELL_STORAGE_KEYS = [
  'mediatree_token',
  'mediatree_library',
  'mediatree_server_url',
  'mediatree_media_token',
  'mediatree_active_theme',
  'mediatree_custom_themes',
  'mediatree_excluded',
  'mediatree_ui_prefs',
  'mediatree_vol',
] as const

/**
 * Prefix families from `05-data-compat.md` §5. `ShellStorageKey` cannot express
 * "one key per movie id" as a literal union, so these are validated by prefix +
 * a purely numeric suffix (CCR-002).
 */
export const SHELL_STORAGE_PREFIXES = ['mediatree_pos_', 'mediatree_vr_'] as const

const SHELL_KEY_SET: ReadonlySet<string> = new Set(SHELL_STORAGE_KEYS)

/**
 * True when `key` is a shell-level key this SDK is allowed to touch **without**
 * the feature prefix. Throws for everything else — a feature that writes its own
 * data through `raw` would silently escape the prefix scheme, which is exactly
 * what CCR-002 exists to prevent.
 */
export function isShellStorageKey(key: string): key is ShellStorageKey {
  if (typeof key !== 'string' || !key) return false
  if (SHELL_KEY_SET.has(key)) return true
  for (const prefix of SHELL_STORAGE_PREFIXES) {
    if (key.startsWith(prefix)) {
      const suffix = key.slice(prefix.length)
      // A numeric id, non-empty, no leading sign / whitespace / dots.
      return /^\d+$/.test(suffix)
    }
  }
  return false
}

export function assertShellStorageKey(key: string): asserts key is ShellStorageKey {
  if (!isShellStorageKey(key)) {
    throw new Error(
      `storage.raw only accepts shell-level keys from 05-data-compat.md §5 ` +
        `(mediatree_token … mediatree_vol, mediatree_pos_<id>, mediatree_vr_<id>); ` +
        `refusing "${String(key)}". Use ctx.storage.get/set/remove for feature data.`,
    )
  }
}

/** `mediatree:<featureId>:` — the prefix every private key gets. */
export function featureStoragePrefix(featureId: string): string {
  if (!featureId || featureId.includes(':') || featureId !== featureId.trim()) {
    throw new Error(`invalid feature id for storage prefix: "${featureId}"`)
  }
  return `mediatree:${featureId}:`
}

/** localStorage / sessionStorage subset the SDK actually uses. */
export interface StorageLike {
  getItem(key: string): string | null
  setItem(key: string, value: string): void
  removeItem(key: string): void
}

function memoryStorage(): StorageLike {
  const map = new Map<string, string>()
  return {
    getItem: key => (map.has(key) ? map.get(key)! : null),
    setItem: (key, value) => void map.set(key, value),
    removeItem: key => void map.delete(key),
  }
}

/**
 * Browsers throw on `localStorage` access in private mode / sandboxed iframes,
 * and Node has no `localStorage` at all. Fall back to an in-memory store so the
 * SDK keeps working (data simply does not persist) instead of crashing a
 * feature on mount.
 */
export function resolveStorage(kind: 'local' | 'session'): StorageLike {
  // Outside a document there is no Web Storage at all. Checking first also keeps
  // Node from emitting its "localStorage needs --localstorage-file" warning.
  const inDocument = typeof window !== 'undefined' || typeof document !== 'undefined'
  if (inDocument) {
    try {
      const store = kind === 'local' ? globalThis.localStorage : globalThis.sessionStorage
      if (store) {
        // Touch it: some engines expose the getter but throw on use.
        const probe = `__mediatree_probe_${kind}`
        store.setItem(probe, '1')
        store.removeItem(probe)
        return store
      }
    } catch {
      // Private mode / sandboxed iframe: fall through to memory.
    }
  }
  return memoryStorage()
}

export interface ScopedStorageOptions {
  featureId: string
  localStorage?: StorageLike
  sessionStorage?: StorageLike
}

/**
 * CCR-002 `ScopedStorage`.
 *
 * - `get/set/remove` always add `mediatree:<featureId>:`.
 * - `raw` never adds a prefix and rejects anything off the whitelist.
 * - `session` is sessionStorage, used by the `scroll_*` family.
 */
export function createScopedStorage(options: ScopedStorageOptions): ScopedStorage {
  const prefix = featureStoragePrefix(options.featureId)
  const local = options.localStorage ?? resolveStorage('local')
  const session = options.sessionStorage ?? resolveStorage('session')

  const scopedKey = (key: string): string => {
    if (typeof key !== 'string' || !key) {
      throw new Error('storage key must be a non-empty string')
    }
    return `${prefix}${key}`
  }

  return {
    get: key => local.getItem(scopedKey(key)),
    set: (key, value) => local.setItem(scopedKey(key), String(value)),
    remove: key => local.removeItem(scopedKey(key)),
    raw: {
      get(key) {
        assertShellStorageKey(key)
        return local.getItem(key)
      },
      set(key, value) {
        assertShellStorageKey(key)
        local.setItem(key, String(value))
      },
      remove(key) {
        assertShellStorageKey(key)
        local.removeItem(key)
      },
    },
    session: {
      get: key => session.getItem(key),
      set: (key, value) => session.setItem(key, String(value)),
      remove: key => session.removeItem(key),
    },
  }
}
