/**
 * The loaders the shell uses in production.
 *
 * `FeatureLoader` (`descriptor.ts`) is the seam tests replace. Two
 * implementations live here:
 *
 * - **`createRemoteLoader`** — `fetch` → SRI check → `import()` from a `blob:` URL
 *   (`04 §6.1` step 2). Verifying *before* evaluating is the whole point: an
 *   `import()` that runs first would already have executed tampered code.
 * - **`createBuiltinLoader`** — resolves the statically imported built-in bundle.
 *   Vite needs a literal `import()` argument per chunk, so the built-ins are
 *   registered by id at build time (`shell/modules/builtinFeatures.ts`).
 *
 * Both return the raw module; `assertModuleShape` decides whether it is usable.
 */

import {
  FeatureLoadError,
  type FeatureDescriptor,
  type FeatureLoader,
  type RawFeatureModule,
} from './descriptor'
import { verifyIntegrity } from './signature'

export interface RemoteLoaderOptions {
  fetchImpl?: typeof fetch
  /** Where the module registry lives; a `blob:` URL is created from a module registry shim. */
  createObjectURL?: (blob: Blob) => string
  revokeObjectURL?: (url: string) => void
  /** Absolute server root used to resolve relative entries. */
  serverUrl?: string
  /** Keeps the blob URL alive; a revoked URL breaks lazy internal imports. */
  keepBlobUrls?: boolean
}

/**
 * Evaluates a remote ESM chunk.
 *
 * The chunk is fetched as bytes so its SRI hash can be checked first; only then is
 * it turned into a `blob:` URL and imported. Relative imports inside the chunk
 * resolve against `import.meta.url`, i.e. the blob URL, which is why remote
 * entries must be self-contained (Vite emits one chunk plus its `_shared`
 * imports, which the server also serves — those use absolute `/modules/...`
 * specifiers and therefore resolve fine from a blob URL).
 */
export function createRemoteLoader(options: RemoteLoaderOptions = {}): FeatureLoader {
  const fetchImpl = options.fetchImpl ?? (typeof fetch === 'function' ? fetch : undefined)
  const createObjectURL =
    options.createObjectURL ??
    (typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function'
      ? (blob: Blob) => URL.createObjectURL(blob)
      : undefined)
  const revokeObjectURL =
    options.revokeObjectURL ??
    (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function'
      ? (url: string) => URL.revokeObjectURL(url)
      : undefined)

  return {
    async load(descriptor: FeatureDescriptor, signal?: AbortSignal): Promise<RawFeatureModule> {
      if (!fetchImpl) {
        throw new FeatureLoadError(descriptor.id, 'fetch', 'fetch is unavailable')
      }
      const url = descriptor.entry
      if (!/^(https?:)?\/\//i.test(url) && !url.startsWith('/')) {
        throw new FeatureLoadError(descriptor.id, 'fetch', `entry is not a resolvable URL: ${url}`)
      }

      let response: Response
      try {
        response = await fetchImpl(url, {
          // Immutable hashed URL (`03 §7`) — a revalidation is pure waste.
          cache: 'force-cache',
          credentials: 'same-origin',
          signal,
        })
      } catch (error) {
        throw new FeatureLoadError(descriptor.id, 'fetch', `entry fetch failed: ${describe(error)}`, error)
      }
      if (!response.ok) {
        throw new FeatureLoadError(descriptor.id, 'fetch', `entry fetch failed (HTTP ${response.status})`)
      }

      const bytes = new Uint8Array(await response.arrayBuffer())
      if (descriptor.integrity) {
        try {
          await verifyIntegrity(bytes, descriptor.integrity)
        } catch (error) {
          throw new FeatureLoadError(descriptor.id, 'integrity', describe(error), error)
        }
      }
      if (!createObjectURL) {
        throw new FeatureLoadError(descriptor.id, 'evaluate', 'URL.createObjectURL is unavailable')
      }

      const blobUrl = createObjectURL(new Blob([bytes], { type: 'text/javascript' }))
      try {
        const module = (await import(/* @vite-ignore */ blobUrl)) as RawFeatureModule
        return module
      } catch (error) {
        throw new FeatureLoadError(descriptor.id, 'evaluate', `entry evaluation failed: ${describe(error)}`, error)
      } finally {
        if (!options.keepBlobUrls && revokeObjectURL) {
          // Revoking immediately breaks lazy `import()` inside the chunk on some
          // engines, so it is deferred a macrotask; `keepBlobUrls` exists for the
          // Android build where the chunk set is fixed and small.
          setTimeout(() => revokeObjectURL(blobUrl), 0)
        }
      }
    },
  }
}

/**
 * Built-in loader: the `import()` targets are literal so Vite emits them as
 * chunks, and the registry maps ids to thunks. A missing id is a *builtin* stage
 * failure, which the error boundary shows with a retry button — that only
 * happens when the shell and the manifest disagree, i.e. a packaging bug.
 */
const CHUNK_RETRY_MS = 1500

export type BuiltinRegistry = Record<string, () => Promise<RawFeatureModule>>

export function createBuiltinLoader(registry: BuiltinRegistry): FeatureLoader {
  return {
    async load(descriptor: FeatureDescriptor): Promise<RawFeatureModule> {
      const thunk = registry[descriptor.id]
      if (!thunk) {
        throw new FeatureLoadError(descriptor.id, 'builtin', `no built-in bundle registered for "${descriptor.id}"`)
      }
      try {
        // 多半是网络抖动或服务刚重启，稍等再取一次。
        return await thunk().catch(async () => {
          await new Promise(resolve => setTimeout(resolve, CHUNK_RETRY_MS))
          return thunk()
        })
      } catch (error) {
        throw new FeatureLoadError(descriptor.id, 'builtin', `built-in bundle failed to load: ${describe(error)}`, error)
      }
    },
  }
}

/** Loader used by the runtime: remote entries fetch, built-ins come from the registry. */
export function createFeatureLoader(options: {
  builtin: BuiltinRegistry
  remote?: RemoteLoaderOptions
}): FeatureLoader {
  const builtin = createBuiltinLoader(options.builtin)
  const remote = createRemoteLoader(options.remote)
  return {
    load(descriptor, signal) {
      return descriptor.source === 'builtin' ? builtin.load(descriptor, signal) : remote.load(descriptor, signal)
    },
  }
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}
