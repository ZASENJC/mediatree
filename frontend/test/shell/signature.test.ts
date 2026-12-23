/**
 * Manifest signature verification and the JCS canonicalisation it signs over.
 *
 * The tests use real Ed25519 (`node:crypto` WebCrypto, the same primitive the
 * browser exposes), so they fail if the canonical form, the base64 handling or the
 * key handling ever drifts from what a packer would produce.
 */
import { describe, expect, it } from 'vitest'
import {
  canonicalizeJson,
  decodeBase64,
  signedPayloadBytes,
  verifyIntegrity,
  verifyManifestSignature,
} from '../../shell/modules/signature'
import { ManifestError, parseManifest } from '../../shell/modules/manifest'
import { compareVersions, parseVersion, satisfiesMinimum } from '../../shell/modules/version'
import { createTestKey, keyringOf, manifestBody, signedManifest, toArrayBuffer } from './helpers'

describe('JCS canonicalisation (RFC 8785 subset)', () => {
  it('sorts object keys', () => {
    expect(canonicalizeJson({ b: 1, a: 2 })).toBe('{"a":2,"b":1}')
  })

  it('keeps array order', () => {
    expect(canonicalizeJson({ a: [3, 1, 2] })).toBe('{"a":[3,1,2]}')
  })

  it('handles nesting, strings, booleans and null', () => {
    expect(canonicalizeJson({ z: [{ b: null, a: true }], a: 'x"y' })).toBe(
      '{"a":"x\\"y","z":[{"a":true,"b":null}]}',
    )
  })

  it('drops undefined members instead of emitting null', () => {
    expect(canonicalizeJson({ a: undefined, b: 1 })).toBe('{"b":1}')
  })

  it('rejects -0 and non-finite numbers', () => {
    expect(() => canonicalizeJson({ a: -0 })).toThrow(/-0/)
    expect(() => canonicalizeJson({ a: Number.NaN })).toThrow(/finite/)
    expect(() => canonicalizeJson({ a: Number.POSITIVE_INFINITY })).toThrow(/finite/)
  })

  it('produces identical bytes for two objects with different key order', () => {
    const a = new TextDecoder().decode(signedPayloadBytes(parseManifest(manifestBody())))
    const body = manifestBody()
    const reordered = parseManifest(
      Object.fromEntries(Object.entries(body).reverse()) as typeof body,
    )
    const b = new TextDecoder().decode(signedPayloadBytes(reordered))
    expect(a).toBe(b)
  })

  it('excludes the signature field from the signed payload', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const payload = JSON.parse(new TextDecoder().decode(signedPayloadBytes(manifest)))
    expect(payload.signature).toBeUndefined()
    expect(payload.schema).toBe(1)
  })
})

describe('base64 decoding', () => {
  it('round-trips a 64-byte signature', () => {
    const bytes = new Uint8Array(64).map((_, i) => i)
    const encoded = btoa(String.fromCharCode(...bytes))
    expect(Array.from(decodeBase64(encoded))).toEqual(Array.from(bytes))
  })

  it('rejects non-base64 input as a signature error', () => {
    expect(() => decodeBase64('!!!')).toThrow(ManifestError)
    expect(() => decodeBase64('abc')).toThrow(/invalid length/)
  })
})

describe('04 §6.1 — signature verification', () => {
  it('accepts a signature produced by the trusted key', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    await expect(verifyManifestSignature(manifest, { keyring: keyringOf([key]) })).resolves.toBe(true)
  })

  it('rejects a manifest with no signature', async () => {
    const key = await createTestKey()
    const manifest = parseManifest(manifestBody())
    await expect(verifyManifestSignature(manifest, { keyring: keyringOf([key]) })).rejects.toThrow(
      /not signed/,
    )
  })

  it('rejects an unknown key id', async () => {
    const key = await createTestKey('k1')
    const other = await createTestKey('k2')
    const manifest = await signedManifest(key)
    await expect(verifyManifestSignature(manifest, { keyring: keyringOf([other]) })).rejects.toThrow(
      /unknown signing key/,
    )
  })

  it('rejects a key that is not 32 raw bytes', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const truncated = new Map([[key.keyId, key.publicKey.slice(0, 16)]])
    await expect(verifyManifestSignature(manifest, { keyring: truncated })).rejects.toThrow(
      /32-byte Ed25519/,
    )
  })

  it('rejects a signature of the wrong length', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const short = { ...manifest, signature: { ...manifest.signature!, sig: 'AAAA' } }
    await expect(verifyManifestSignature(short, { keyring: keyringOf([key]) })).rejects.toThrow(
      /64 bytes/,
    )
  })

  it('rejects any mutation of a signed field', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const mutated = { ...manifest, contract_version: '9.9.9' }
    await expect(verifyManifestSignature(mutated, { keyring: keyringOf([key]) })).rejects.toThrow(
      /does not match/,
    )
  })
})

describe('feature entry integrity (SRI)', () => {
  it('accepts a matching sha384 hash', async () => {
    const bytes = new TextEncoder().encode('export default 1')
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-384', toArrayBuffer(bytes)))
    const encoded = btoa(String.fromCharCode(...digest))
    await expect(verifyIntegrity(bytes, `sha384-${encoded}`)).resolves.toBe(true)
  })

  it('rejects a mismatching hash', async () => {
    const bytes = new TextEncoder().encode('export default 1')
    await expect(verifyIntegrity(bytes, 'sha384-AAAA')).rejects.toThrow(/integrity mismatch/)
  })

  it('rejects an unsupported algorithm', async () => {
    await expect(verifyIntegrity(new Uint8Array([1]), 'md5-abc')).rejects.toThrow(
      /unsupported integrity algorithm/,
    )
  })
})

describe('version comparison', () => {
  it('parses dotted versions', () => {
    expect(parseVersion('1.2.03')).toEqual({ major: 1, minor: 2, patch: 3 })
    expect(parseVersion('1.2')).toEqual({ major: 1, minor: 2, patch: 0 })
    expect(parseVersion('1')).toEqual({ major: 1, minor: 0, patch: 0 })
  })

  it('rejects malformed versions', () => {
    for (const bad of ['', 'v1.2.3', '1.2.3.4', '1.x', '1..2', '1.2.3-rc1']) {
      expect(parseVersion(bad), bad).toBeNull()
    }
  })

  it('orders numerically, not lexicographically', () => {
    expect(compareVersions('1.1.10', '1.1.9')).toBeGreaterThan(0)
    expect(compareVersions('1.10.0', '1.9.0')).toBeGreaterThan(0)
    expect(compareVersions('1.1.01', '1.1.01')).toBe(0)
    expect(compareVersions('1.0.0', '1.0.1')).toBeLessThan(0)
  })

  it('answers "is this shell new enough"', () => {
    expect(satisfiesMinimum('1.1.01', '1.1.00')).toBe(true)
    expect(satisfiesMinimum('1.1.01', '1.1.01')).toBe(true)
    expect(satisfiesMinimum('1.1.01', '1.1.02')).toBe(false)
    expect(satisfiesMinimum('2.0.0', '1.9.99')).toBe(true)
  })

  it('throws on an unparsable version instead of guessing', () => {
    expect(() => compareVersions('nope', '1.0.0')).toThrow(/invalid version/)
  })
})
