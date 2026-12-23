/**
 * `@mediatree/sdk` — `FeatureContext` implementation.
 *
 * Contract sources:
 * - `docs/rust-refactor/03-contracts.md` §9 (the whole interface)
 * - `docs/rust-refactor/ccr/CCR-001-location-state.md` (`locationState` / `onNavigate`)
 * - `docs/rust-refactor/ccr/CCR-002-storage-prefix.md` (`storage.raw` / `storage.session`)
 * - `docs/rust-refactor/05-data-compat.md` §5 (the eleven localStorage keys + the
 *   `scroll_*` family must not be renamed or reformatted)
 *
 * Nothing here assumes the Rust backend: every path, header and body is the one
 * the frozen Python backend already serves (`contracts/routes.yaml`,
 * `contract_version 1.0.0`), so ADR-001 (the front end must keep working against
 * Python) holds by construction.
 */
export type * from './types'
export { sha256Hex, tokenFingerprint, utf8Bytes } from './sha256'
export { buildCacheKey, buildScopePrefix, normalizeCacheUrl, scopeFrom, CACHE_KEY_SEPARATOR } from './cacheKey'
export { ScopedApiCache } from './apiCache'
export type { CacheEntry, CacheLookup, ApiCacheOptions } from './apiCache'
export { combineSignals, createApiClient } from './apiClient'
export type { ApiClientOptions } from './apiClient'
export { createLifetime, createDisposedLifetime } from './lifetime'
export {
  assertShellStorageKey,
  createScopedStorage,
  featureStoragePrefix,
  isShellStorageKey,
  resolveStorage,
  SHELL_STORAGE_KEYS,
  SHELL_STORAGE_PREFIXES,
} from './storage'
export type { ScopedStorageOptions, StorageLike } from './storage'
export { createMediaService, readMediaTokenRecord } from './media'
export type { MediaServiceOptions, StoredMediaToken } from './media'
export { createEventBus, createNavigationService, createUiService, createDefaultUiService } from './navigation'
export type { UiServiceOptions } from './navigation'
export { createMutableSession } from './session'
export { createSessionService } from './sessionBridge'
export type { MutableSession } from './session'
export { createFeatureContext, defineFeature, SDK_CONTRACT_VERSION } from './createFeatureContext'
export type { CreateFeatureContextOptions, FeatureHostAdapter } from './createFeatureContext'
