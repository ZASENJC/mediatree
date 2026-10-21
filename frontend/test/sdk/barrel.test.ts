/**
 * Public surface of `@mediatree/sdk`.
 *
 * The barrel has to satisfy two consumers at once: the existing pages (which
 * import the legacy modules exactly as they did from `src/`) and the feature
 * packages that will receive a `FeatureContext`. If this test breaks, one of the
 * two lost an export.
 */
import { describe, expect, it } from 'vitest'
import * as sdk from '../../sdk/index'
import { createFeatureContext, defineFeature, SDK_CONTRACT_VERSION } from '../../sdk/context/createFeatureContext'
import { createMutableSession } from '../../sdk/context/session'
import { createMemoryStorage, createMockFetch, createNavigation } from './helpers'

describe('sdk barrel — legacy exports are preserved', () => {
  it('still exposes everything F1 moved out of src/', () => {
    for (const name of [
      'api',
      'clearCache',
      'ensureMediaToken',
      'getActiveLibrary',
      'getApiBase',
      'getMediaTokenSync',
      'getServerUrl',
      'getToken',
      'isNativeApp',
      'resolveApiUrl',
      'resolveMediaUrl',
      'setActiveLibrary',
      'setServerUrl',
      'setToken',
      'staffList',
    ]) {
      expect(sdk).toHaveProperty(name)
    }
  })
})

describe('sdk barrel — FeatureContext surface', () => {
  it('exposes the constructors a shell needs', () => {
    for (const name of [
      'createFeatureContext',
      'createLifetime',
      'createScopedStorage',
      'createSessionService',
      'createMediaService',
      'createApiClient',
      'ScopedApiCache',
      'buildCacheKey',
      'tokenFingerprint',
      'isShellStorageKey',
      'SHELL_STORAGE_KEYS',
      'SHELL_STORAGE_PREFIXES',
      'defineFeature',
      'SDK_CONTRACT_VERSION',
    ]) {
      expect(sdk).toHaveProperty(name)
    }
  })

  it('builds a usable context through the public entry point', async () => {
    const mock = createMockFetch()
    const navigation = createNavigation()
    const context = createFeatureContext({
      featureId: 'home',
      session: createMutableSession({ token: 't', activeLibrary: '/l', serverUrl: 'https://s1' }),
      navigation: navigation.adapter,
      storage: { localStorage: createMemoryStorage(), sessionStorage: createMemoryStorage() },
      fetchImpl: mock.fetchImpl,
      apiBase: () => 'https://s1/api',
    })

    await context.api.get('/movies')
    expect(mock.calls[0].url).toBe('https://s1/api/movies')
    expect(SDK_CONTRACT_VERSION).toBe('1.0.0')
    await context.lifetime.dispose()
  })

  it('exports defineFeature through the barrel', () => {
    const mod = defineFeature({
      id: 'home',
      version: '1.0.0',
      sdk: '1',
      routes: ['/'],
      mount: () => {},
      dispose: () => {},
    })
    expect(mod.sdk).toBe('1')
  })
})
