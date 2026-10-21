/**
 * `/modules/manifest.json` — the frontend feature-package manifest.
 *
 * Contract source: `docs/rust-refactor/03-contracts.md` §9.1 (shape) and
 * §6.1 of `04-hot-swap.md` (when it is used). The endpoint is **public** and
 * `Cache-Control: no-store` (`03 §7` "不缓存"), so the shell always asks the
 * network and never reads it from the HTTP cache.
 *
 * Everything in this file is a pure function over already-fetched data: loading
 * (network, timeout, signature) lives in `loader.ts`, so the validation rules
 * can be unit-tested without a browser or a server.
 */

import { compareVersions, parseVersion } from './version'

export const FEATURE_MANIFEST_SCHEMA = 1

/** `sdk` major the shell implements (`FeatureModule.sdk === '1'`). */
export const SUPPORTED_SDK_MAJOR = 1

export interface FeatureManifestEntry {
  id: string
  version: string
  kind: 'frontend-feature' | 'frontend-extension'
  /** URL (relative to the server) of the ESM entry chunk. */
  entry: string
  css: string[]
  routes: string[]
  requires_api: string[]
  /** Optional SRI hash (`sha384-…`); verified before the chunk is evaluated. */
  integrity?: string
}

export interface ManifestSignature {
  alg: 'ed25519'
  key_id: string
  /** base64 signature over the JCS-canonicalised manifest body (signature removed). */
  sig: string
}

export interface FeatureManifest {
  schema: number
  sdk: string
  shell_min: string
  contract_version: string
  version?: string
  features: FeatureManifestEntry[]
  /**
   * `react` / `react-dom` / `react-router-dom` are provided by the shell; the
   * feature bundles declare them as externals and this map tells the browser
   * where to find the very same instances (`04 §6.1` step 2, ADR-010).
   */
  import_map: Record<string, string>
  signature?: ManifestSignature
}

/**
 * Why the shell fell back to its built-in bundle. `04 §6.1` lists four
 * situations and every one of them has to end in a silent fallback, so the
 * reason is carried around for the `/settings` module panel instead of being
 * thrown at the user.
 */
export type ManifestFallbackReason =
  /** Network error, timeout, non-2xx, or a body that is not JSON. */
  | 'network'
  /** `/modules/manifest.json` does not exist — the Python backend (ADR-001). */
  | 'endpoint_missing'
  /** The body parsed but does not match `03 §9.1`. */
  | 'schema'
  /** Signature present but invalid, or required and absent. */
  | 'signature'
  /** `shell_min` / `sdk` / `contract_version` the shell cannot satisfy. */
  | 'incompatible'

export class ManifestError extends Error {
  readonly reason: ManifestFallbackReason

  constructor(reason: ManifestFallbackReason, message: string) {
    super(message)
    this.name = 'ManifestError'
    this.reason = reason
  }
}

const ID_RE = /^[a-z][a-z0-9_-]{0,63}$/

function fail(reason: ManifestFallbackReason, message: string): never {
  throw new ManifestError(reason, message)
}

function asRecord(value: unknown, what: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    fail('schema', `${what} must be an object`)
  }
  return value as Record<string, unknown>
}

function asString(value: unknown, what: string): string {
  if (typeof value !== 'string' || !value) fail('schema', `${what} must be a non-empty string`)
  return value
}

function asStringArray(value: unknown, what: string): string[] {
  if (!Array.isArray(value)) fail('schema', `${what} must be an array`)
  return value.map((item, index) => asString(item, `${what}[${index}]`))
}

function parseEntry(value: unknown, index: number): FeatureManifestEntry {
  const raw = asRecord(value, `features[${index}]`)
  const kind = asString(raw.kind, `features[${index}].kind`)
  if (kind !== 'frontend-feature' && kind !== 'frontend-extension') {
    fail('schema', `features[${index}].kind must be frontend-feature or frontend-extension`)
  }
  const id = asString(raw.id, `features[${index}].id`)
  if (!ID_RE.test(id)) fail('schema', `features[${index}].id is not a valid module id: "${id}"`)
  const routes = raw.routes === undefined ? [] : asStringArray(raw.routes, `features[${index}].routes`)
  if (kind === 'frontend-feature' && routes.length === 0) {
    fail('schema', `features[${index}].routes must not be empty`)
  }
  const integrity =
    raw.integrity === undefined ? undefined : asString(raw.integrity, `features[${index}].integrity`)
  return {
    id,
    version: asString(raw.version, `features[${index}].version`),
    kind,
    entry: asString(raw.entry, `features[${index}].entry`),
    css: raw.css === undefined ? [] : asStringArray(raw.css, `features[${index}].css`),
    routes,
    requires_api:
      raw.requires_api === undefined
        ? []
        : asStringArray(raw.requires_api, `features[${index}].requires_api`),
    ...(integrity ? { integrity } : {}),
  }
}

/**
 * Structural validation only: no version compatibility, no signature.
 * Returns a normalised manifest or throws a `ManifestError('schema')`.
 */
export function parseManifest(value: unknown): FeatureManifest {
  const raw = asRecord(value, 'manifest')
  if (raw.schema !== FEATURE_MANIFEST_SCHEMA) {
    fail('schema', `manifest.schema must be ${FEATURE_MANIFEST_SCHEMA}`)
  }
  if (!Array.isArray(raw.features)) fail('schema', 'manifest.features must be an array')

  const features = raw.features.map(parseEntry)
  const seen = new Set<string>()
  for (const feature of features) {
    if (seen.has(feature.id)) fail('schema', `duplicate feature id: ${feature.id}`)
    seen.add(feature.id)
  }

  const importMapRaw = asRecord(raw.import_map, 'manifest.import_map')
  const importMap: Record<string, string> = {}
  for (const [specifier, target] of Object.entries(importMapRaw)) {
    importMap[specifier] = asString(target, `manifest.import_map["${specifier}"]`)
  }

  const signatureRaw =
    raw.signature === undefined ? undefined : asRecord(raw.signature, 'manifest.signature')
  let signature: ManifestSignature | undefined
  if (signatureRaw) {
    const alg = asString(signatureRaw.alg, 'manifest.signature.alg')
    if (alg !== 'ed25519') fail('schema', 'manifest.signature.alg must be ed25519')
    signature = {
      alg,
      key_id: asString(signatureRaw.key_id, 'manifest.signature.key_id'),
      sig: asString(signatureRaw.sig, 'manifest.signature.sig'),
    }
  }

  const version = raw.version === undefined ? undefined : asString(raw.version, 'manifest.version')

  return {
    schema: FEATURE_MANIFEST_SCHEMA,
    sdk: asString(raw.sdk, 'manifest.sdk'),
    shell_min: asString(raw.shell_min, 'manifest.shell_min'),
    contract_version: asString(raw.contract_version, 'manifest.contract_version'),
    ...(version ? { version } : {}),
    features,
    import_map: importMap,
    ...(signature ? { signature } : {}),
  }
}

export interface CompatibilityOptions {
  /** Shell version, e.g. `1.1.01` from `VERSION`. */
  shellVersion: string
  /** Contract version the shell's SDK implements (`SDK_CONTRACT_VERSION`). */
  contractVersion: string
}

/**
 * `04 §6.1` step 1: `shell_min` and `sdk` must be compatible. A manifest asks for
 * a **minimum** shell, so a newer shell loading an older manifest is fine; a
 * manifest built for a newer shell is not, and neither is a different SDK major.
 *
 * The SDK side is a major check on purpose: `FeatureModule.sdk` is the literal
 * `'1'`, so a manifest that speaks a different SDK major cannot be loaded at all.
 * The `contract_version` only has to be parseable — the API cache already keys on
 * it (`03 §9`), which keeps two contract versions from sharing cached responses.
 */
export function assertCompatible(manifest: FeatureManifest, options: CompatibilityOptions): void {
  const sdkMajor = String(manifest.sdk).split('.')[0]
  if (sdkMajor !== String(SUPPORTED_SDK_MAJOR)) {
    fail('incompatible', `manifest.sdk "${manifest.sdk}" is not SDK ${SUPPORTED_SDK_MAJOR}`)
  }
  if (!parseVersion(options.shellVersion)) {
    fail('incompatible', `invalid shell version: ${JSON.stringify(options.shellVersion)}`)
  }
  if (!parseVersion(manifest.shell_min)) {
    fail('incompatible', `invalid manifest.shell_min: ${JSON.stringify(manifest.shell_min)}`)
  }
  if (compareVersions(options.shellVersion, manifest.shell_min) < 0) {
    fail(
      'incompatible',
      `manifest.shell_min ${manifest.shell_min} is newer than shell ${options.shellVersion}`,
    )
  }
  if (!parseVersion(manifest.contract_version)) {
    fail('incompatible', `invalid manifest.contract_version: ${JSON.stringify(manifest.contract_version)}`)
  }
}
