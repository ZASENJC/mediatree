/**
 * The shell's manifest state: what loaded, what it means, what the `/settings`
 * module panel shows (`04-hot-swap.md` §6.1 step 4).
 *
 * This is the single owner of "are we on the server's feature packages or on the
 * shell's built-in bundle". Everything else asks it, so the answer cannot drift
 * between the loader, the error boundary and the settings panel.
 */

import type { FeatureDescriptor } from './descriptor'
import { loadManifest, type ManifestLoadResult } from './manifestLoader'
import type { FeatureManifest, ManifestFallbackReason } from './manifest'
import type { SigningKeyring } from './signature'

/** What the module panel in `/settings` renders. */
export interface ShellManifestStatus {
  /** `remote` = server packages, `builtin` = the shell's own bundle. */
  mode: 'remote' | 'builtin'
  /** Why we fell back; `null` while remote packages are active. */
  reason: ManifestFallbackReason | null
  /** Human-readable (Chinese) explanation for the settings panel. */
  message: string
  /** Manifest URL that was attempted, for the panel and for bug reports. */
  url: string
  /** `manifest.version`, when present. */
  version: string | null
  /** Number of feature packages the manifest described. */
  featureCount: number
  /** Last error text, kept for the panel's details line. */
  detail: string | null
}

export interface ManifestManagerOptions {
  /**
   * Server root. A function is re-evaluated on every refresh because the Android
   * build lets the user type the server URL at login (`04 §6.1` "Android 中来自
   * 打包进 APK"; `06`/F8 keep this behaviour).
   */
  serverUrl?: string | (() => string)
  shellVersion: string
  contractVersion: string
  keyring: SigningKeyring
  fetchImpl?: typeof fetch
  timeoutMs?: number
  signal?: AbortSignal
}

export interface ManifestManagerEvents {
  onChange(status: ShellManifestStatus): void
  /** Remote feature descriptors to apply to the catalogue. */
  onRemote(features: FeatureDescriptor[], manifest: FeatureManifest): void
}

/**
 * `04 §6.1` step 4: the fallback message is shown **in `/settings`**, never as a
 * dialog. These strings are the exact user-visible copy.
 */
export const BUILTIN_MODE_MESSAGE = '正在使用内置版本'
export const REMOTE_MODE_MESSAGE = '正在使用服务器版本'

export const REASON_DETAIL: Record<ManifestFallbackReason, string> = {
  network: '无法从服务器获取功能包清单',
  endpoint_missing: '服务器没有提供功能包清单（旧版本后端）',
  schema: '功能包清单格式不正确',
  signature: '功能包清单签名校验未通过',
  incompatible: '功能包清单与当前应用壳版本不兼容',
}

export function builtinStatus(
  reason: ManifestFallbackReason,
  detail: string | null,
  url: string,
): ShellManifestStatus {
  return {
    mode: 'builtin',
    reason,
    message: BUILTIN_MODE_MESSAGE,
    url,
    version: null,
    featureCount: 0,
    detail: detail ?? REASON_DETAIL[reason],
  }
}

export function remoteStatus(manifest: FeatureManifest, url: string): ShellManifestStatus {
  return {
    mode: 'remote',
    reason: null,
    message: REMOTE_MODE_MESSAGE,
    url,
    version: manifest.version ?? null,
    featureCount: manifest.features.length,
    detail: null,
  }
}

/**
 * Loads the manifest once at boot and re-checks when the server / session changes.
 *
 * `loadManifest` never throws and never returns a partial success, so the only
 * decision here is remote-vs-builtin. The returned status is also what the panel
 * reads, which keeps "回退时显示内置版本" honest: it reports what actually
 * happened on this boot, not what the code intended.
 */
export class ManifestManager {
  private readonly options: ManifestManagerOptions
  private readonly events: ManifestManagerEvents
  private status: ShellManifestStatus
  private inflight: Promise<ShellManifestStatus> | null = null

  constructor(options: ManifestManagerOptions, events: ManifestManagerEvents) {
    this.options = options
    this.events = events
    this.status = builtinStatus('endpoint_missing', null, '')
  }

  current(): ShellManifestStatus {
    return this.status
  }

  /** Loads (or re-loads) the manifest; concurrent calls share one request. */
  refresh(): Promise<ShellManifestStatus> {
    if (this.inflight) return this.inflight
    this.inflight = this.load().finally(() => {
      this.inflight = null
    })
    return this.inflight
  }

  private async load(): Promise<ShellManifestStatus> {
    const serverUrl =
      typeof this.options.serverUrl === 'function' ? this.options.serverUrl() : this.options.serverUrl ?? ''
    const result: ManifestLoadResult = await loadManifest({
      serverUrl,
      shellVersion: this.options.shellVersion,
      contractVersion: this.options.contractVersion,
      keyring: this.options.keyring,
      fetchImpl: this.options.fetchImpl,
      timeoutMs: this.options.timeoutMs,
      signal: this.options.signal,
    })

    const next = result.ok
      ? remoteStatus(result.manifest, result.url)
      : builtinStatus(result.reason, result.message, result.url)

    this.status = next
    this.events.onChange(next)
    if (result.ok) this.events.onRemote(result.features, result.manifest)
    return next
  }
}
