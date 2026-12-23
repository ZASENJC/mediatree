/**
 * Manifest signature verification (`04-hot-swap.md` §6.1 step 1).
 *
 * The signing scheme mirrors the module manifest in `contracts/manifest.schema.json`
 * and `rust/xtask/src/pack.rs`: the signature covers the manifest with the
 * `signature` field removed, canonicalised with **JCS** (RFC 8785), and verified
 * with Ed25519 over the raw 32-byte public key.
 *
 * Why not just trust HTTPS? Because the manifest is what tells the shell **which
 * code to execute**. The server can be a user-hosted box, a TLS-terminating
 * reverse proxy or a LAN address on Android, so integrity has to travel with the
 * document. `§6.1` consequently lists "签名错误" as one of the four fallback
 * triggers, and the fallback is the safe direction: no key → no remote features.
 *
 * WebCrypto's Ed25519 (`subtle.verify({name:'Ed25519'})`) is available in Chrome
 * 137+, Safari 17+ and Node 20+, i.e. everywhere this app runs (Capacitor ships
 * modern WebViews). Where it is missing the verifier reports "unsupported",
 * which the loader turns into a fallback rather than into a silent pass.
 */

import type { FeatureManifest } from './manifest'
import { ManifestError } from './manifest'

export type SigningKeyring = ReadonlyMap<string, Uint8Array>

export interface VerifyManifestOptions {
  keyring: SigningKeyring
}

/**
 * Canonical JSON (RFC 8785 / JCS) for the value shapes a manifest can contain:
 * objects, arrays, strings, finite numbers, booleans and null.
 *
 * Deliberate restrictions compared to the full spec:
 * - numbers are rejected when they are not finite or when they are a `-0`,
 *   because ECMAScript's `String(n)` is only JCS-compatible for plain decimals;
 * - no `undefined`, no functions, no cycles.
 * Every manifest field is a string, number, boolean, array or object, so the
 * subset is sufficient and failures are loud instead of producing a signature
 * that silently disagrees with the packer.
 */
export function canonicalizeJson(value: unknown): string {
  return canonicalize(value, '$')
}

function canonicalize(value: unknown, path: string): string {
  if (value === null) return 'null'
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) throw new Error(`JCS: ${path} is not a finite number`)
    if (Object.is(value, -0)) throw new Error(`JCS: ${path} is -0`)
    return JSON.stringify(value)
  }
  if (typeof value === 'string') return JSON.stringify(value)
  if (Array.isArray(value)) {
    return `[${value.map((item, index) => canonicalize(item, `${path}[${index}]`)).join(',')}]`
  }
  if (typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>).filter(
      ([, item]) => item !== undefined,
    )
    // UTF-16 code unit ordering, which is what JCS requires for keys.
    entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    const body = entries
      .map(([key, item]) => `${JSON.stringify(key)}:${canonicalize(item, `${path}.${key}`)}`)
      .join(',')
    return `{${body}}`
  }
  throw new Error(`JCS: ${path} has an unsupported type (${typeof value})`)
}

/** The exact bytes the publisher signs: the manifest minus `signature`. */
export function signedPayloadBytes(manifest: FeatureManifest): Uint8Array {
  const { signature: _signature, ...body } = manifest
  return new TextEncoder().encode(canonicalizeJson(body))
}

const BASE64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'

/** Strict base64 → bytes. Accepts standard base64 only (no URL-safe, no padding games). */
export function decodeBase64(input: string): Uint8Array {
  if (typeof input !== 'string' || !/^[A-Za-z0-9+/]*={0,2}$/.test(input)) {
    throw new ManifestError('signature', 'manifest.signature.sig is not valid base64')
  }
  const padded = input.endsWith('=') ? input : input
  if (padded.length % 4 !== 0) {
    throw new ManifestError('signature', 'manifest.signature.sig has an invalid length')
  }
  const clean = padded.replace(/=+$/, '')
  const out = new Uint8Array(Math.floor((clean.length * 3) / 4))
  let index = 0
  for (let i = 0; i < clean.length; i += 4) {
    const a = BASE64_ALPHABET.indexOf(clean[i])
    const b = BASE64_ALPHABET.indexOf(clean[i + 1] ?? 'A')
    const c = BASE64_ALPHABET.indexOf(clean[i + 2] ?? 'A')
    const d = BASE64_ALPHABET.indexOf(clean[i + 3] ?? 'A')
    if (a < 0 || b < 0 || c < 0 || d < 0) {
      throw new ManifestError('signature', 'manifest.signature.sig is not valid base64')
    }
    const triple = (a << 18) | (b << 12) | (c << 6) | d
    if (index < out.length) out[index++] = (triple >> 16) & 0xff
    if (index < out.length) out[index++] = (triple >> 8) & 0xff
    if (index < out.length) out[index++] = triple & 0xff
  }
  return out
}

function subtleCrypto(): SubtleCrypto | null {
  const cryptoObject = (globalThis as { crypto?: Crypto }).crypto
  return cryptoObject?.subtle ?? null
}

/**
 * `true` only when the manifest carries a signature from a known key and that
 * signature verifies. Anything else throws a `ManifestError('signature')`, so a
 * caller cannot accidentally treat "no signature" as success.
 */
export async function verifyManifestSignature(
  manifest: FeatureManifest,
  options: VerifyManifestOptions,
): Promise<true> {
  const signature = manifest.signature
  if (!signature) {
    throw new ManifestError('signature', 'manifest is not signed')
  }
  if (signature.alg !== 'ed25519') {
    throw new ManifestError('signature', `unsupported signature algorithm: ${signature.alg}`)
  }
  const publicKey = options.keyring.get(signature.key_id)
  if (!publicKey) {
    throw new ManifestError('signature', `unknown signing key: ${signature.key_id}`)
  }
  if (publicKey.byteLength !== 32) {
    throw new ManifestError(
      'signature',
      `signing key ${signature.key_id} is not a raw 32-byte Ed25519 public key`,
    )
  }
  const subtle = subtleCrypto()
  if (!subtle) {
    throw new ManifestError('signature', 'WebCrypto Ed25519 is unavailable in this runtime')
  }

  const signatureBytes = decodeBase64(signature.sig)
  if (signatureBytes.byteLength !== 64) {
    throw new ManifestError(
      'signature',
      `manifest.signature.sig must be 64 bytes, got ${signatureBytes.byteLength}`,
    )
  }

  let verified = false
  try {
    const key = await subtle.importKey('raw', toArrayBuffer(publicKey), { name: 'Ed25519' }, false, [
      'verify',
    ])
    verified = await subtle.verify(
      { name: 'Ed25519' },
      key,
      toArrayBuffer(signatureBytes),
      toArrayBuffer(signedPayloadBytes(manifest)),
    )
  } catch (error) {
    throw new ManifestError(
      'signature',
      `Ed25519 verification failed: ${error instanceof Error ? error.message : String(error)}`,
    )
  }
  if (!verified) {
    throw new ManifestError('signature', 'manifest signature does not match its body')
  }
  return true
}

/**
 * Subresource-integrity check for a feature entry chunk (`features[].integrity`).
 * The shell fetches the chunk as bytes, verifies it and only then evaluates it
 * from a `blob:` URL — verifying after `import()` would be too late.
 */
export async function verifyIntegrity(bytes: Uint8Array, integrity: string): Promise<true> {
  const [algorithm, expected] = integrity.split('-')
  const digestName =
    algorithm === 'sha384' ? 'SHA-384' : algorithm === 'sha256' ? 'SHA-256' : algorithm === 'sha512' ? 'SHA-512' : ''
  if (!digestName) {
    throw new ManifestError('signature', `unsupported integrity algorithm: ${algorithm}`)
  }
  const subtle = subtleCrypto()
  if (!subtle) {
    throw new ManifestError('signature', 'WebCrypto is unavailable in this runtime')
  }
  const digest = new Uint8Array(await subtle.digest(digestName, toArrayBuffer(bytes)))
  const actual = encodeBase64(digest)
  if (actual !== expected) {
    throw new ManifestError('signature', `integrity mismatch: expected ${integrity}`)
  }
  return true
}

function encodeBase64(bytes: Uint8Array): string {
  let binary = ''
  for (const byte of bytes) binary += String.fromCharCode(byte)
  return btoa(binary)
}

/** `Uint8Array` → `ArrayBuffer` slice, because WebCrypto rejects typed-array views. */
export function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new ArrayBuffer(bytes.byteLength)
  new Uint8Array(copy).set(bytes)
  return copy
}
