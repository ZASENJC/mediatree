/**
 * Setup file for the DOM (jsdom) shell tests.
 *
 * Three environment gaps that React 18 and the shell hit under Vitest, none of them
 * caused by application code:
 *
 * 1. `IS_REACT_ACT_ENVIRONMENT` — without it, `act()` works but React logs
 *    "The current testing environment is not configured to support act(...)" on
 *    every update, which buries real warnings.
 * 2. `localStorage` — Node 22+ defines an experimental `localStorage` global that
 *    shadows jsdom's. Under Vitest it resolves to Node's, which is **undefined**
 *    without `--localstorage-file`, so `window.localStorage.clear()` throws. The
 *    shell's storage-key contract (`05-data-compat.md` §5) cannot be tested without
 *    a working store, so a spec-shaped `Storage` is installed when jsdom's is
 *    missing or unusable.
 * 3. `matchMedia` — several pages feature-detect it (`features/detail/Detail.tsx`,
 *    `shell/useMediaGridMotion.ts`); jsdom has no implementation.
 *
 * Deliberately minimal: no fake timers, no global `fetch` stub. Each test injects
 * what it needs (`test/shell/helpers.ts`), so a failure is never the harness's.
 */

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean | undefined
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

/** Minimal `Storage` implementation, used only when the environment has none. */
function createMemoryStorage(): Storage {
  const map = new Map<string, string>()
  return {
    get length() {
      return map.size
    },
    key(index: number) {
      return [...map.keys()][index] ?? null
    },
    getItem(key: string) {
      return map.has(key) ? map.get(key)! : null
    },
    setItem(key: string, value: string) {
      map.set(String(key), String(value))
    },
    removeItem(key: string) {
      map.delete(String(key))
    },
    clear() {
      map.clear()
    },
  } as Storage
}

function ensureStorage(name: 'localStorage' | 'sessionStorage'): void {
  if (typeof window === 'undefined') return
  let existing: Storage | undefined
  try {
    existing = (window as unknown as Record<string, Storage | undefined>)[name]
    if (existing) existing.length // touching `length` is enough to detect a broken shim
  } catch {
    existing = undefined
  }
  if (existing) return
  const storage = createMemoryStorage()
  Object.defineProperty(window, name, { value: storage, configurable: true })
  Object.defineProperty(globalThis, name, { value: storage, configurable: true })
}

if (typeof window !== 'undefined') {
  ensureStorage('localStorage')
  ensureStorage('sessionStorage')

  if (typeof window.matchMedia !== 'function') {
    window.matchMedia = (query: string) =>
      ({
        matches: false,
        media: query,
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => false,
      }) as unknown as MediaQueryList
  }
}

export {}
