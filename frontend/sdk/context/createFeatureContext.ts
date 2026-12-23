import { createApiClient } from './apiClient'
import { ScopedApiCache } from './apiCache'
import { createLifetime } from './lifetime'
import { createMediaService } from './media'
import { createDefaultUiService, createEventBus, createNavigationService } from './navigation'
import { createSessionService } from './sessionBridge'
import { createScopedStorage } from './storage'
import type { StorageLike } from './storage'
import type {
  Capabilities,
  FeatureContext,
  FeatureModule,
  ModuleState,
  NavigationAdapter,
  NavigationInfo,
  SessionService,
  ThemeService,
  ThemeTokens,
  UiService,
} from './types'

/** Shell side of `ctx.host` (`03-contracts.md` §9, §7). */
export interface FeatureHostAdapter {
  shellVersion: string
  capabilities(): Promise<Capabilities>
  moduleStatus(id: string): ModuleState | 'unknown'
}

export interface CreateFeatureContextOptions {
  /** Feature id, e.g. `home`. Also the `storage` prefix and the cache dimension. */
  featureId: string
  /** Contract version the feature was built against (manifest `contract_version`). */
  contractVersion?: string
  /** Defaults to a new {@link createLifetime} owned by this context. */
  lifetime?: FeatureContext['lifetime']
  session?: SessionService
  navigation?: NavigationAdapter
  storage?: {
    localStorage?: StorageLike
    sessionStorage?: StorageLike
  }
  ui?: UiService
  theme?: {
    tokens(): ThemeTokens
    onChange(cb: () => void): () => void
  }
  host?: FeatureHostAdapter
  /** Shared cache (the shell keeps one per feature; tests may inject one). */
  cache?: ScopedApiCache
  /** Injectable for tests. */
  fetchImpl?: typeof fetch
  /** Overridable so tests do not need `window`. */
  apiBase?(): string
  /** Called on 401; the shell clears the session so every feature reacts. */
  onUnauthorized?(sentToken: string): void
}

/**
 * The `contract_version` the SDK was built against. `contracts/routes.yaml`
 * and `contracts/openapi.yaml` both say `1.0.0`; a feature built against a
 * different version gets a different cache namespace, which is the whole point
 * of having the dimension in the key.
 */
export const SDK_CONTRACT_VERSION = '1.0.0'

const SDKS = '1'

function defaultNavigation(): NavigationAdapter {
  // A context without a router still has to answer `locationState()`.
  let current: NavigationInfo = { pathname: '/', search: '', state: null }
  return {
    navigate(to, options) {
      const [pathname, search = ''] = to.split('?')
      current = { pathname, search: search ? `?${search}` : '', state: options?.state ?? null }
    },
    current: () => current,
    subscribe: () => () => {},
  }
}

function defaultHost(): FeatureHostAdapter {
  return {
    shellVersion: '0.0.0',
    capabilities: async () => ({ shellVersion: '0.0.0', modules: {}, capabilities: {} }),
    moduleStatus: () => 'unknown',
  }
}

function defaultTheme(): ThemeService {
  const listeners = new Set<() => void>()
  return {
    tokens: () => ({}),
    onChange(cb) {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
  }
}

/**
 * Build a `FeatureContext`.
 *
 * Lifecycle wiring that matters for `04-hot-swap.md` §6.3:
 * - `session.onChange` clears the whole API cache (a different account/server
 *   must never see the previous one's data);
 * - `events.emit` with `invalidate` tags drops just those entries;
 * - `lifetime.dispose()` clears cache entries and subscriptions this context
 *   created, in addition to timers / listeners / the `AbortSignal`.
 */
export function createFeatureContext(options: CreateFeatureContextOptions): FeatureContext {
  const featureId = options.featureId
  const contractVersion = options.contractVersion ?? SDK_CONTRACT_VERSION
  const lifetime = options.lifetime ?? createLifetime(featureId)
  const session = options.session ?? defaultSession()
  const navigation = options.navigation ?? defaultNavigation()
  const cache = options.cache ?? new ScopedApiCache()

  const apiBase = options.apiBase ?? (() => buildApiBase(session.serverUrl()))

  const api = createApiClient({
    featureId,
    contractVersion,
    session,
    signal: lifetime.signal,
    fetchImpl: options.fetchImpl,
    apiBase,
    cache,
    onDispose: fn => lifetime.onDispose(fn),
    onUnauthorized: options.onUnauthorized,
  })

  const media = createMediaService({
    session,
    apiBase,
    post: (url, body, requestOptions) =>
      api.post(url, body, { cache: false, keepCache: true, signal: requestOptions?.signal }),
    onDispose: fn => lifetime.onDispose(fn),
  })

  const { bus } = createEventBus(event => {
    if (event.invalidate && event.invalidate.length) api.invalidate(event.invalidate)
  })

  const navigationService = createNavigationService(navigation)

  // Note: the session → "clear the whole cache" rule (03 §9) lives inside
  // `createApiClient`, which registers the subscription on the lifetime. A
  // disposed feature therefore leaves no handler behind in the shell's
  // `resetHandlers` Set (S2 in `specs/frontend-inventory.md`).

  const storage = createScopedStorage({
    featureId,
    localStorage: options.storage?.localStorage,
    sessionStorage: options.storage?.sessionStorage,
  })

  const theme = options.theme ?? defaultTheme()
  const host = options.host ?? defaultHost()

  const context: FeatureContext = {
    api,
    media,
    session,
    navigate: navigationService.navigate,
    locationState: navigationService.locationState,
    onNavigate: navigationService.onNavigate,
    events: bus,
    ui: options.ui ?? createDefaultUiService(),
    theme,
    storage,
    lifetime,
    host,
  }

  return context
}

function buildApiBase(serverUrl: string): string {
  const normalized = (serverUrl || '').replace(/\/+$/, '')
  return normalized ? `${normalized}/api` : '/api'
}

function defaultSession(): SessionService {
  return createSessionService()
}

/**
 * Identity helper from `03-contracts.md` §9. It exists so feature modules get
 * their generic `snapshot` type inferred and so the shell can recognise an SDK
 * module by `sdk === '1'` instead of trusting a shape.
 */
export function defineFeature<S>(module: FeatureModule<S>): FeatureModule<S> & { sdk: typeof SDKS } {
  if (!module || typeof module !== 'object') {
    throw new Error('defineFeature expects an object')
  }
  if (!module.id) throw new Error('defineFeature: module.id is required')
  if (!module.version) throw new Error(`defineFeature(${module.id}): module.version is required`)
  if (!Array.isArray(module.routes) || module.routes.length === 0) {
    throw new Error(`defineFeature(${module.id}): module.routes must be a non-empty array`)
  }
  if (typeof module.mount !== 'function') {
    throw new Error(`defineFeature(${module.id}): module.mount is required`)
  }
  if (typeof module.dispose !== 'function') {
    throw new Error(`defineFeature(${module.id}): module.dispose is required`)
  }
  return { ...module, sdk: SDKS }
}
