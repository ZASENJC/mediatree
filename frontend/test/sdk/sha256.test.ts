import { describe, expect, it } from 'vitest'
import { sha256Hex, tokenFingerprint, utf8Bytes } from '../../sdk/context/sha256'
import { buildCacheKey, normalizeCacheUrl } from '../../sdk/context/cacheKey'

// Known-answer vectors from FIPS 180-4 / NIST. If these fail, the cache key no
// longer matches the contract string `sha256(token)[:8]` and any Rust-side or
// tooling-side key derivation would disagree.
const VECTORS: Array<[string, string]> = [
  ['', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855'],
  ['abc', 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'],
  ['abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq',
    '248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1'],
  ['The quick brown fox jumps over the lazy dog',
    'd7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592'],
]

describe('sha256Hex', () => {
  for (const [input, expected] of VECTORS) {
    it(`matches the NIST vector for ${JSON.stringify(input).slice(0, 24)}`, () => {
      expect(sha256Hex(input)).toBe(expected)
    })
  }

  it('handles multi-byte UTF-8 (no latin-1 truncation)', () => {
    // Precomputed: printf '中文' | shasum -a 256
    expect(sha256Hex('中文')).toBe('72726d8818f693066ceb69afa364218b692e62ea92b385782363780f47529c21')
  })

  it('hashes across the 64-byte block boundary', () => {
    const input = 'a'.repeat(1000)
    // Precomputed with node:crypto for the regression guard.
    expect(sha256Hex(input)).toBe('41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3')
  })

  it('utf8Bytes encodes surrogate pairs as 4 bytes', () => {
    expect([...utf8Bytes('😀')]).toEqual([0xf0, 0x9f, 0x98, 0x80])
  })
})

describe('tokenFingerprint', () => {
  it('is the first 8 hex chars of sha256(token)', () => {
    expect(tokenFingerprint('abc')).toBe('ba7816bf')
    expect(tokenFingerprint('abc')).toHaveLength(8)
  })

  it('never embeds the raw token', () => {
    const token = 'auth:123:nonce:deadbeef'
    expect(tokenFingerprint(token)).not.toContain(token)
  })
})

describe('normalizeCacheUrl', () => {
  it('keeps GET urls verbatim', () => {
    expect(normalizeCacheUrl('/movies?limit=5', 'GET')).toBe('/movies?limit=5')
  })

  it('distinguishes non-GET verbs from GET on the same path', () => {
    expect(normalizeCacheUrl('/movies', 'POST')).not.toBe(normalizeCacheUrl('/movies', 'GET'))
  })

  it('appends the body hash only when given', () => {
    expect(normalizeCacheUrl('/scan', 'POST', 'abc')).toBe('POST /scan#abc')
  })
})

describe('buildCacheKey — 03-contracts.md §9 format', () => {
  const scope = {
    serverUrl: 'https://a.example',
    tokenFingerprint: 'ba7816bf',
    activeLibrary: '/media/anime',
    featureId: 'home',
    contractVersion: '1.0.0',
  }

  it('is the six-part key in the documented order', () => {
    expect(buildCacheKey({ url: '/movies?limit=5', scope })).toBe(
      'https://a.example | ba7816bf | /media/anime | home | 1.0.0 | /movies?limit=5',
    )
  })

  it('changes when any one dimension changes', () => {
    const base = buildCacheKey({ url: '/movies', scope })
    expect(buildCacheKey({ url: '/movies', scope: { ...scope, serverUrl: 'https://b.example' } })).not.toBe(base)
    expect(buildCacheKey({ url: '/movies', scope: { ...scope, tokenFingerprint: 'deadbeef' } })).not.toBe(base)
    expect(buildCacheKey({ url: '/movies', scope: { ...scope, activeLibrary: '/media/movies' } })).not.toBe(base)
    expect(buildCacheKey({ url: '/movies', scope: { ...scope, featureId: 'folder' } })).not.toBe(base)
    expect(buildCacheKey({ url: '/movies', scope: { ...scope, contractVersion: '1.1.0' } })).not.toBe(base)
  })
})
