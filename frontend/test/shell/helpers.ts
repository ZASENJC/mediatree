/**
 * Helpers for the shell tests: a real Ed25519 signer (so signature tests exercise
 * the same code path the release key would) and a `fetch` double that speaks the
 * four fallback situations from `04-hot-swap.md` §6.1.
 */
import { webcrypto } from 'node:crypto'
import { canonicalizeJson, toArrayBuffer } from '../../shell/modules/signature'
import type { FeatureManifest } from '../../shell/modules/manifest'

export interface TestKey {
  keyId: string
  /** Raw 32-byte public key, as the shell's keyring holds it. */
  publicKey: Uint8Array
  sign(body: unknown): Promise<string>
}

/**
 * Ed25519 test key. Node's `webcrypto` is the same implementation the browser
 * exposes, so signing here proves the verifier's JCS + base64 handling, not a
 * reimplementation of it.
 */
export async function createTestKey(keyId = 'mediatree-release-test'): Promise<TestKey> {
  const pair = (await webcrypto.subtle.generateKey({ name: 'Ed25519' }, true, [
    'sign',
    'verify',
  ])) as unknown as CryptoKeyPair
  const raw = new Uint8Array(await webcrypto.subtle.exportKey('raw', pair.publicKey))
  return {
    keyId,
    publicKey: raw,
    async sign(body: unknown) {
      const signature = await webcrypto.subtle.sign(
        { name: 'Ed25519' },
        pair.privateKey,
        new TextEncoder().encode(canonicalizeJson(body)),
      )
      return Buffer.from(new Uint8Array(signature)).toString('base64')
    },
  }
}

export function keyringOf(keys: TestKey[]): Map<string, Uint8Array> {
  return new Map(keys.map(key => [key.keyId, key.publicKey]))
}

/** A valid manifest body (no `signature`), shaped per `03-contracts.md` §9.1. */
export function manifestBody(overrides: Partial<FeatureManifest> = {}): Omit<FeatureManifest, 'signature'> {
  return {
    schema: 1,
    sdk: '1',
    shell_min: '1.1.00',
    contract_version: '1.0.0',
    version: '1.1.02',
    features: [
      {
        id: 'home',
        version: '1.1.02',
        kind: 'frontend-feature',
        entry: '/modules/home/1.1.02-abc123/index.js',
        css: ['/modules/home/1.1.02-abc123/index.css'],
        routes: ['/'],
        requires_api: ['catalog.read@1'],
      },
    ],
    import_map: {
      react: '/modules/_shared/react-18.3.1.js',
      'react-dom/client': '/modules/_shared/react-dom-18.3.1.js',
      'react-router-dom': '/modules/_shared/react-router-dom-6.30.4.js',
    },
    ...overrides,
  }
}

export async function signedManifest(key: TestKey, overrides: Partial<FeatureManifest> = {}): Promise<FeatureManifest> {
  const body = manifestBody(overrides)
  return {
    ...body,
    signature: { alg: 'ed25519', key_id: key.keyId, sig: await key.sign(body) },
  }
}

export interface FetchRoute {
  /** `'json'` sends a JSON body; anything else sends `body` with `contentType`. */
  body: string
  status?: number
  contentType?: string
}

export interface FetchDouble {
  (input: RequestInfo | URL, init?: RequestInit): Promise<Response>
  urls(): string[]
  inits(): RequestInit[]
}

export function createFetchDouble(route: FetchRoute | ((url: string) => FetchRoute | Error)): FetchDouble {
  const urls: string[] = []
  const inits: RequestInit[] = []
  const impl = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const url = String(input)
    urls.push(url)
    inits.push(init ?? {})
    const resolved = typeof route === 'function' ? route(url) : route
    if (resolved instanceof Error) throw resolved
    const status = resolved.status ?? 200
    return new Response(resolved.body, {
      status,
      headers: {
        'content-type': resolved.contentType ?? 'application/json',
      },
    })
  }
  return Object.assign(impl, { urls: () => urls, inits: () => inits }) as FetchDouble
}

/** The Python backend's answer: the SPA fallback returns `index.html` with 200. */
export function spaFallbackResponse(): FetchRoute {
  return { body: '<!doctype html><html><head><title>MediaTree</title></head></html>', contentType: 'text/html' }
}

export { toArrayBuffer }
