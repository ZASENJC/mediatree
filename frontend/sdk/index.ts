/**
 * `@mediatree/sdk` entry point — skeleton only.
 *
 * Task card F1 (npm workspaces restructure) only establishes the package
 * boundary. The real `FeatureContext` / scoped API cache / lifetime toolkit is
 * task card F2, and the contract for its type definitions is owned by the
 * contract owner (`docs/rust-refactor/03-contracts.md` §9, CCR-001, CCR-002).
 *
 * Until F2 lands, feature packages keep importing the concrete modules below
 * exactly as they did from `src/`; nothing here changes runtime behaviour.
 */
export { api } from './api'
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
