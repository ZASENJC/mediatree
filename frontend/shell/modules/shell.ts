/**
 * Shell assembly: the object graph the app runs on.
 *
 * One place builds and owns the pieces `04-hot-swap.md` §6 talks about, so the
 * React components only read from it:
 *
 * ```
 * shellHistory ──┬─ shell <HistoryRouter>
 *                └─ feature roots (each in its own React root)
 * safePoint ──── swap gate (§6.2 安全点)
 * playbackLock → playbackMonitor → pins player / extension-ass / extension-vr
 * manifest     → catalog → runtime → mount points
 * ```
 *
 * The graph is built once in `main.tsx` and exported as `shell`. Tests build their
 * own instances through the constructors instead of touching this singleton.
 */

import { FeatureCatalog } from './catalog'
import { createShellHistory, type ShellHistory } from './history'
import { createFeatureLoader } from './loaders'
import { FeatureRuntime, PlaybackLock, PLAYBACK_FEATURE_IDS } from './runtime'
import { SafePointGate } from './safePoint'
import { signOutOnExpiry } from './sessionExpiry'
import { ManifestManager, type ShellManifestStatus } from './manifestState'
import { builtinDescriptors, createBuiltinRegistry, BUILTIN_BUNDLE_VERSION } from './builtinBundle'
import { createPlaybackMonitor, type PlaybackMonitor } from './playbackMonitor'
import { createShellFeatureContext, readThemeTokens, subscribeThemeChanges } from './shellContext'
import { SHELL_CONTRACT_VERSION, SHELL_VERSION } from './shellInfo'
import { decodeBase64 } from './signature'
import { resolveKeyring } from './manifestLoader'
import { installImportMap, installManifestImportMap } from './importMap'
import { shellImportMap } from './shellImportMap'
import type { FeatureDescriptor } from './descriptor'
import { getServerUrl } from '../../sdk/api'

/** Debug/diagnostics surface, also used by the E2E evidence scripts. */
export interface ShellDiagnostics {
  shellVersion: string
  contractVersion: string
  manifest: () => ShellManifestStatus
  features: () => Array<{ id: string; version: string; source: string; pinned: boolean; mounted: boolean }>
  stats: (featureId: string) => ReturnType<FeatureRuntime['stats']>
  safePoint: () => ReturnType<SafePointGate['snapshot']>
  playback: () => { playing: boolean; holders: number; fontUrl: string | null; pending: string[] }
  importMap: () => Record<string, string>
  /** Drives a swap by hand; the mount point is the normal entry point. */
  swap: (featureId: string, descriptor: FeatureDescriptor) => Promise<unknown>
  /** Mounts a descriptor into an explicit element (evidence scripts, debugging). */
  mount: (featureId: string, descriptor: FeatureDescriptor, element: HTMLElement) => Promise<unknown>
  unmount: (featureId: string) => Promise<unknown>
  /**
   * Registers a descriptor in the catalogue. This is how a remote manifest adds a
   * feature the shell does not ship; the evidence script also uses it to register a
   * deliberately broken package so the error boundary is exercised through the real
   * route → mount point → boundary path.
   */
  injectFeature: (descriptor: FeatureDescriptor) => void
  fallBack: (featureId: string) => FeatureDescriptor | null
  /** Live playback-lock state, including the deferred swap queue. */
  lock: () => { active: boolean; holders: number; fontUrl: string | null; pending: string[] }
  /**
   * Mounts a feature whose entry throws, to exercise the error boundary in a
   * browser. The loader is injectable, so this exists only in diagnostics, never
   * on the production path.
   */
  mountBroken: (featureId: string, element: HTMLElement) => Promise<unknown>
}

export interface Shell {
  history: ShellHistory
  catalog: FeatureCatalog
  runtime: FeatureRuntime
  safePoint: SafePointGate
  playbackLock: PlaybackLock
  playbackMonitor: PlaybackMonitor
  manifest: ManifestManager
  manifestStatus(): ShellManifestStatus
  refreshManifest(): Promise<ShellManifestStatus>
  onManifestChange(cb: (status: ShellManifestStatus) => void): () => void
  /** Feature rows for the `/settings` module panel. */
  featuresSnapshot(): FeatureRow[]
  subscribeFeatures(cb: () => void): () => void
  /** Playback lock state for the same panel. */
  playbackSnapshot(): PlaybackSnapshot
  subscribePlayback(cb: () => void): () => void
  diagnostics: ShellDiagnostics
}

/** One row of the `/settings` module panel (`04 §6.1` step 4). */
export interface FeatureRow {
  id: string
  version: string
  source: FeatureDescriptor['source']
  pinned: boolean
  mounted: boolean
}

export interface PlaybackSnapshot {
  playing: boolean
  holders: number
  fontUrl: string | null
  pending: string[]
}

export interface CreateShellOptions {
  history?: ShellHistory
  shellVersion?: string
  contractVersion?: string
  builtin?: FeatureDescriptor[]
  fetchImpl?: typeof fetch
  manifestTimeoutMs?: number
  doc?: Document
}

/**
 * Trusted signing keys. Sources, in precedence order:
 *
 * 1. `window.__MT_SHELL_KEYRING__` — how a deployment provisions a key without a
 *    rebuild (a `key_id → base64` map);
 * 2. `VITE_MT_SHELL_KEYRING` — build-time JSON of the same shape.
 *
 * An empty keyring is a valid state: it means "no server packages are trusted",
 * which `loadManifest` reports as `signature` and which the shell treats as the
 * documented fallback (`04 §6.1`). It is never a silent accept.
 */
export function shellKeyring(): ReturnType<typeof resolveKeyring> {
  const injected = (globalThis as { __MT_SHELL_KEYRING__?: Record<string, string> }).__MT_SHELL_KEYRING__
  let fromEnv: Record<string, string> | undefined
  const raw = (import.meta as unknown as { env?: Record<string, string | undefined> }).env?.VITE_MT_SHELL_KEYRING
  if (raw) {
    try {
      const parsed: unknown = JSON.parse(raw)
      if (parsed && typeof parsed === 'object') fromEnv = parsed as Record<string, string>
    } catch (error) {
      // A malformed build-time key is a packaging bug: fail loud, because silently
      // ignoring it would silently disable remote packages on every deploy.
      console.error('[shell] VITE_MT_SHELL_KEYRING is not valid JSON', error)
    }
  }
  return resolveKeyring([injected, fromEnv], decodeBase64)
}

export function createShell(options: CreateShellOptions = {}): Shell {
  const shellVersion = options.shellVersion ?? SHELL_VERSION
  const contractVersion = options.contractVersion ?? SHELL_CONTRACT_VERSION
  const doc = options.doc ?? (typeof document !== 'undefined' ? document : undefined)
  const history = options.history ?? createShellHistory()
  const builtin = options.builtin ?? builtinDescriptors()

  // The import map has to exist before any feature chunk is imported (§6.1 step 2).
  if (doc) installImportMap(shellImportMap(), { doc })

  const safePoint = new SafePointGate({ settleMs: 0 })
  const playbackLock = new PlaybackLock()

  const statusListeners = new Set<(status: ShellManifestStatus) => void>()
  const catalog = new FeatureCatalog({ builtin, playbackLock })

  const loader = createFeatureLoader({
    builtin: createBuiltinRegistry({ history }),
    remote: { fetchImpl: options.fetchImpl },
  })

  const runtime = new FeatureRuntime({
    loader,
    doc,
    createContext: descriptor =>
      createShellFeatureContext({
        featureId: descriptor.id,
        shellVersion,
        contractVersion,
        history,
        host: {
          shellVersion,
          capabilities: async () => ({
            shellVersion,
            modules: {},
            capabilities: {},
          }),
          moduleStatus: () => 'unknown',
        },
        themeTokens: () => readThemeTokens(doc ?? document),
        onThemeChange: cb => subscribeThemeChanges(cb, doc ?? document),
      }),
  })

  const keyring = shellKeyring()
  const manifest = new ManifestManager(
    {
      // The server can change at runtime (the login screen accepts a URL, and the
      // Android build starts without one), so it is re-read on every refresh.
      serverUrl: () => getServerUrl(),
      shellVersion,
      contractVersion,
      keyring,
      fetchImpl: options.fetchImpl,
      timeoutMs: options.manifestTimeoutMs,
    },
    {
      onChange(status) {
        for (const listener of [...statusListeners]) listener(status)
      },
      onRemote(features, info) {
        // `04 §6.1` step 2: the manifest's import map has to be in the document
        // *before* the first remote entry is imported, which is why this happens
        // here and not lazily inside the loader.
        try {
          installManifestImportMap(info.import_map, doc)
        } catch (error) {
          // Conflicting specifiers mean the running shell already committed to a
          // different React; falling back to built-ins is the safe outcome, and it
          // is what `04 §6.1` prescribes for an unusable manifest.
          console.error('[shell] manifest import map conflicts with the shell', error)
          return
        }
        catalog.applyRemote(features, info.version ?? null)
      },
    },
  )

  // The panel re-renders on any of: manifest applied, feature mounted/swapped,
  // playback started/stopped. One subscriber set per concern keeps the snapshot
  // functions stable (`useSyncExternalStore` requires that).
  const featureListeners = new Set<() => void>()
  const playbackListeners = new Set<() => void>()
  let featureRows: FeatureRow[] = []
  let playbackRow: PlaybackSnapshot = { playing: false, holders: 0, fontUrl: null, pending: [] }

  const publishFeatures = () => {
    featureRows = catalog.all().map(descriptor => ({
      id: descriptor.id,
      version: descriptor.version,
      source: descriptor.source,
      pinned: catalog.isPinned(descriptor.id),
      mounted: runtime.isMounted(descriptor.id),
    }))
    for (const listener of [...featureListeners]) listener()
  }

  const playbackMonitor = createPlaybackMonitor({
    playbackLock,
    safePoint,
    doc,
    onChange(active) {
      playbackRow = {
        playing: active,
        holders: playbackLock.holdersCount,
        fontUrl: playbackLock.subtitleFontUrl,
        pending: playbackLock.pendingIds(),
      }
      for (const listener of [...playbackListeners]) listener()
      // The pin set follows the lock: this is what "播放中不切换" reads from.
      if (active) catalog.pin(PLAYBACK_FEATURE_IDS)
      else catalog.unpin()
      publishFeatures()
    },
  })

  publishFeatures()

  const shell: Shell = {
    history,
    catalog,
    runtime,
    safePoint,
    playbackLock,
    playbackMonitor,
    manifest,
    manifestStatus: () => manifest.current(),
    // 没有可信的公钥时，取回来的清单一定会被拒绝，不必请求。
    refreshManifest: async () => (keyring.size > 0 ? manifest.refresh() : manifest.current()),
    onManifestChange(cb) {
      statusListeners.add(cb)
      return () => {
        statusListeners.delete(cb)
      }
    },
    featuresSnapshot: () => featureRows,
    subscribeFeatures(cb) {
      featureListeners.add(cb)
      return () => {
        featureListeners.delete(cb)
      }
    },
    playbackSnapshot: () => playbackRow,
    subscribePlayback(cb) {
      playbackListeners.add(cb)
      return () => {
        playbackListeners.delete(cb)
      }
    },
    diagnostics: {
      shellVersion,
      contractVersion,
      manifest: () => manifest.current(),
      features: () =>
        catalog.all().map(descriptor => ({
          id: descriptor.id,
          version: descriptor.version,
          source: descriptor.source,
          pinned: catalog.isPinned(descriptor.id),
          mounted: runtime.isMounted(descriptor.id),
        })),
      stats: featureId => runtime.stats(featureId),
      safePoint: () => safePoint.snapshot(),
      playback: () => ({
        playing: playbackMonitor.playing(),
        holders: playbackLock.holdersCount,
        fontUrl: playbackLock.subtitleFontUrl,
        pending: playbackLock.pendingIds(),
      }),
      swap: async (featureId, descriptor) => {
        const element = doc?.querySelector<HTMLElement>(`[data-mt-feature-root="${featureId}"]`)
        if (!element) throw new Error(`no mount point for "${featureId}"`)
        const result = await runtime.swap(featureId, descriptor, element, {
          canSwap: () => !playbackLock.locks(featureId),
        })
        // A successful swap changes which version the *catalogue* reports, which is
        // what the settings panel and the next mount read.
        if (result.swapped) {
          catalog.activate(descriptor)
          publishFeatures()
        }
        return result
      },
      injectFeature: descriptor => {
        catalog.activate(descriptor)
        publishFeatures()
      },
      mount: async (featureId, descriptor, element) => {
        // Register in the catalogue first: the panel, the lock and a later `swap`
        // all resolve versions through it.
        catalog.activate(descriptor)
        // Mirror what a mount point does: mark the element before mounting, because
        // `swap` locates the mount point by this attribute.
        element.setAttribute('data-mt-feature-root', featureId)
        element.closest('.mt-feature-region')?.setAttribute('data-mt-feature-region', featureId)
        const mounted = await runtime.mount(descriptor, element, {
          props: { params: {}, search: '', featureId },
        })
        publishFeatures()
        return mounted
      },
      unmount: featureId => runtime.unmount(featureId),
      fallBack: featureId =>
        catalog.fallBackToBuiltin(featureId, builtin.find(item => item.id === featureId) ?? null),
      lock: () => ({
        active: playbackLock.active,
        holders: playbackLock.holdersCount,
        fontUrl: playbackLock.subtitleFontUrl,
        pending: playbackLock.pendingIds(),
      }),
      mountBroken: async (featureId, element) => {
        const descriptor: FeatureDescriptor = {
          id: featureId,
          version: '0.0.00-broken',
          kind: 'frontend-feature',
          source: 'builtin',
          entry: `builtin:${featureId}`,
          css: [],
          routes: [],
          requires_api: [],
        }
        // A module that satisfies the shape and throws in `mount`, i.e. the failure
        // the boundary has to contain.
        const brokenLoader = {
          async load() {
            return {
              id: featureId,
              version: '0.0.00-broken',
              sdk: '1',
              routes: [],
              mount() {
                throw new Error('e2e: feature package failed to mount')
              },
              dispose() {},
            }
          },
        }
        const brokenRuntime = new FeatureRuntime({
          loader: brokenLoader,
          createContext: () =>
            createShellFeatureContext({
              featureId,
              shellVersion,
              contractVersion,
              history,
              host: { shellVersion, capabilities: async () => ({ shellVersion, modules: {}, capabilities: {} }), moduleStatus: () => 'unknown' },
              themeTokens: () => readThemeTokens(doc ?? document),
            }),
        })
        return brokenRuntime.mount(descriptor, element, { props: { params: {}, search: '' } })
      },
      importMap: () => shellImportMap({ BASE_URL: '/' }).imports,
    },
  }

  signOutOnExpiry(shell)

  const host = globalThis as { __MT_SHELL__?: ShellDiagnostics }
  host.__MT_SHELL__ = shell.diagnostics

  return shell
}

/**
 * Loads the manifest for the server the user is currently talking to.
 *
 * `04 §6.1` asks the shell for the manifest "启动时", and `06 §6.1`'s Android case
 * means the server can change at runtime (the login screen accepts a URL), so the
 * reload happens when the session reports a new server. A failing reload keeps the
 * previously mounted versions running — a *newer* shell never downgrades what is
 * already displayed, it only refuses to load.
 */
export async function refreshShellManifest(shell: Shell, serverUrl = getServerUrl()): Promise<ShellManifestStatus> {
  const status = await shell.manifest.refresh()
  void serverUrl
  return status
}

export { BUILTIN_BUNDLE_VERSION }
