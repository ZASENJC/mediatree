/**
 * Loading `/modules/manifest.json` with the fallback rules of
 * `04-hot-swap.md` §6.1.
 *
 * The rule that shapes this file is "以下情况**一律**回退到应用壳内置版本":
 * network failure, bad signature, incompatible version, and **no manifest
 * endpoint at all** (the Python backend, ADR-001). A fallback is not an error the
 * user sees — it is recorded as a *state* and surfaced only in the `/settings`
 * module panel ("正在使用内置版本").
 *
 * The Python backend deserves a note: it serves `index.html` through
 * `SPAFallbackMiddleware` for unknown non-API paths, so `GET
 * /modules/manifest.json` answers **200 text/html**, not 404. Reporting that as
 * "schema error" would be dishonest in the settings panel and would mask a real
 * regression on a Rust server, so a non-JSON content type is classified as
 * `endpoint_missing`.
 */

import {
  assertCompatible,
  ManifestError,
  parseManifest,
  type FeatureManifest,
  type ManifestFallbackReason,
} from './manifest'
import { verifyManifestSignature, type SigningKeyring } from './signature'
import type { FeatureDescriptor } from './descriptor'

export const MANIFEST_PATH = '/modules/manifest.json'
export const DEFAULT_MANIFEST_TIMEOUT_MS = 5000

export interface ManifestLoadOptions {
  /** Server root without a trailing slash; `''` means same origin. */
  serverUrl: string
  shellVersion: string
  contractVersion: string
  /** Trusted public keys, `key_id` → raw 32-byte Ed25519 key. */
  keyring: SigningKeyring
  fetchImpl?: typeof fetch
  timeoutMs?: number
  signal?: AbortSignal
  /** Tests inject a clock so the timeout path is deterministic. */
  setTimeoutImpl?: typeof setTimeout
  clearTimeoutImpl?: typeof clearTimeout
}

export interface ManifestLoaded {
  ok: true
  manifest: FeatureManifest
  features: FeatureDescriptor[]
  /** Absolute manifest URL, for the settings panel. */
  url: string
}

export interface ManifestFailed {
  ok: false
  reason: ManifestFallbackReason
  message: string
  url: string
  /** HTTP status when the request got one. */
  status?: number
}

export type ManifestLoadResult = ManifestLoaded | ManifestFailed

export function manifestUrl(serverUrl: string): string {
  const base = (serverUrl || '').replace(/\/+$/, '')
  return base ? `${base}${MANIFEST_PATH}` : MANIFEST_PATH
}

function looksLikeJson(contentType: string | null): boolean {
  if (!contentType) return true // Some servers omit it; fall through to parsing.
  const value = contentType.toLowerCase()
  return value.includes('json') || value.includes('application/octet-stream')
}

function looksLikeHtml(contentType: string | null, body: string): boolean {
  if (contentType && contentType.toLowerCase().includes('text/html')) return true
  return /^\s*<(!doctype|html)/i.test(body)
}

/**
 * Fetches and fully validates the manifest. **Never throws**: every failure is a
 * `{ok:false}` result so the caller cannot accidentally skip the fallback.
 */
export async function loadManifest(options: ManifestLoadOptions): Promise<ManifestLoadResult> {
  const url = manifestUrl(options.serverUrl)
  const fetchImpl = options.fetchImpl ?? (typeof fetch === 'function' ? fetch : undefined)
  if (!fetchImpl) {
    return { ok: false, reason: 'network', message: 'fetch is unavailable', url }
  }

  const timeoutMs = options.timeoutMs ?? DEFAULT_MANIFEST_TIMEOUT_MS
  const setTimer = options.setTimeoutImpl ?? setTimeout
  const clearTimer = options.clearTimeoutImpl ?? clearTimeout
  const controller = new AbortController()
  const onOuterAbort = () => controller.abort()
  if (options.signal) {
    if (options.signal.aborted) controller.abort()
    else options.signal.addEventListener('abort', onOuterAbort, { once: true })
  }
  let timedOut = false
  const timer = setTimer(() => {
    timedOut = true
    controller.abort()
  }, timeoutMs)

  let response: Response
  let body: string
  try {
    response = await fetchImpl(url, {
      // `03 §7`: the manifest is not cacheable — it is how a new release reaches
      // the shell, so a stale copy would pin users to an old feature set.
      cache: 'no-store',
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
      signal: controller.signal,
    })
    body = await response.text()
  } catch (error) {
    if (timedOut) {
      return { ok: false, reason: 'network', message: `manifest request timed out after ${timeoutMs}ms`, url }
    }
    const message = error instanceof Error ? error.message : String(error)
    return { ok: false, reason: 'network', message: `manifest request failed: ${message}`, url }
  } finally {
    clearTimer(timer)
    options.signal?.removeEventListener?.('abort', onOuterAbort)
  }

  const status = response.status
  const contentType = response.headers?.get?.('content-type') ?? null
  if (status === 404 || status === 405 || status === 501) {
    return { ok: false, reason: 'endpoint_missing', message: `no manifest endpoint (HTTP ${status})`, url, status }
  }
  if (!response.ok) {
    return { ok: false, reason: 'network', message: `manifest request failed (HTTP ${status})`, url, status }
  }
  if (!looksLikeJson(contentType) || looksLikeHtml(contentType, body)) {
    // The Python backend's SPA fallback answers with index.html here (ADR-001).
    return {
      ok: false,
      reason: 'endpoint_missing',
      message: `manifest endpoint returned ${contentType ?? 'a non-JSON body'}`,
      url,
      status,
    }
  }

  let parsed: unknown
  try {
    parsed = JSON.parse(body)
  } catch (error) {
    return {
      ok: false,
      reason: 'schema',
      message: `manifest is not valid JSON: ${error instanceof Error ? error.message : String(error)}`,
      url,
      status,
    }
  }

  let manifest: FeatureManifest
  try {
    manifest = parseManifest(parsed)
    assertCompatible(manifest, {
      shellVersion: options.shellVersion,
      contractVersion: options.contractVersion,
    })
    await verifyManifestSignature(manifest, { keyring: options.keyring })
  } catch (error) {
    const reason: ManifestFallbackReason =
      error instanceof ManifestError ? error.reason : 'schema'
    return {
      ok: false,
      reason,
      message: error instanceof Error ? error.message : String(error),
      url,
      status,
    }
  }

  return { ok: true, manifest, features: toDescriptors(manifest), url }
}

/**
 * Manifest entries become descriptors for the runtime. A remote descriptor keeps
 * its immutable hash URL (`03 §7`) and its SRI hash; the `source` flag is what
 * lets the settings panel say where a feature came from.
 */
export function toDescriptors(manifest: FeatureManifest): FeatureDescriptor[] {
  return manifest.features.map(feature => ({
    id: feature.id,
    version: feature.version,
    kind: feature.kind,
    source: 'remote' as const,
    entry: feature.entry,
    css: [...feature.css],
    routes: [...feature.routes],
    requires_api: [...feature.requires_api],
    ...(feature.integrity ? { integrity: feature.integrity } : {}),
  }))
}

/**
 * Trusted keys for signature verification.
 *
 * Precedence (first one wins per `key_id`, so a build cannot be downgraded by a
 * runtime-injected key):
 * 1. explicit option (tests, embedders),
 * 2. `window.__MT_SHELL_KEYRING__` — how a deployment provisions a key without a
 *    rebuild,
 * 3. `VITE_MT_SHELL_KEYRING` — build-time key(s) baked into the shell.
 *
 * Values are standard base64 raw Ed25519 public keys. A malformed entry aborts
 * keyring construction instead of being skipped: silently dropping a key would
 * turn "signed by the release key" into "falls back to built-in", which is the
 * failure mode hardest to notice.
 */
export function resolveKeyring(
  sources: Array<Record<string, string> | undefined>,
  decode: (value: string) => Uint8Array,
): SigningKeyring {
  const keyring = new Map<string, Uint8Array>()
  for (const source of sources) {
    if (!source) continue
    for (const [keyId, encoded] of Object.entries(source)) {
      if (keyring.has(keyId)) continue
      keyring.set(keyId, decode(encoded))
    }
  }
  return keyring
}
