/**
 * `@mediatree/sdk` entry point.
 *
 * Two layers live here:
 *
 * 1. **Legacy re-exports** (below the `FeatureContext` block). These are the
 *    modules F1 moved out of `src/` — `api`, `cache`, `store`, `scroll`,
 *    `theme`, … Existing pages keep importing them exactly as before, so F2 does
 *    not change any runtime behaviour for the current app.
 * 2. **`FeatureContext`** (F2, `context/`). The contract members are typed in
 *    `context/types.ts` and assembled by `createFeatureContext`. Feature
 *    packages (F4+) get one of these from the shell (F3) instead of importing
 *    module singletons.
 *
 * Contract sources: `docs/rust-refactor/03-contracts.md` §9,
 * `ccr/CCR-001-location-state.md`, `ccr/CCR-002-storage-prefix.md`.
 */
export { api, staffList } from './api'
export {
  clearCache,
  ensureMediaToken,
  getActiveLibrary,
  getApiBase,
  getMediaTokenSync,
  getServerUrl,
  getToken,
  isNativeApp,
  resolveApiUrl,
  resolveMediaUrl,
  setActiveLibrary,
  setServerUrl,
  setToken,
} from './api'
export type * from './api'

// ─── F2: FeatureContext ────────────────────────────────────────────────────

export * from './context/types'
export * from './context/index'
