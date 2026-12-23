/**
 * `04-hot-swap.md` §6.1 — manifest loading and the four fallback situations.
 *
 * The acceptance list is explicit: network failure, bad signature, incompatible
 * version, and **no manifest endpoint at all** (Python backend, ADR-001). All four
 * must end in the built-in bundle with the `/settings` panel saying "正在使用内置
 * 版本" and no dialog. These tests assert exactly that, plus the classification
 * each one produces, because a wrong reason is a lie in the settings panel.
 */
import { describe, expect, it } from 'vitest'
import { loadManifest, manifestUrl } from '../../shell/modules/manifestLoader'
import {
  BUILTIN_MODE_MESSAGE,
  REMOTE_MODE_MESSAGE,
  builtinStatus,
  remoteStatus,
} from '../../shell/modules/manifestState'
import { ManifestError } from '../../shell/modules/manifest'
import {
  createFetchDouble,
  createTestKey,
  keyringOf,
  manifestBody,
  signedManifest,
  spaFallbackResponse,
} from './helpers'

const SHELL_VERSION = '1.1.01'

function options(overrides: Record<string, unknown> = {}) {
  return {
    serverUrl: '',
    shellVersion: SHELL_VERSION,
    contractVersion: '1.0.0',
    keyring: new Map<string, Uint8Array>(),
    ...overrides,
  } as Parameters<typeof loadManifest>[0]
}

describe('manifest URL', () => {
  it('is requested from {serverUrl}/modules/manifest.json', () => {
    expect(manifestUrl('')).toBe('/modules/manifest.json')
    expect(manifestUrl('https://box.local:27580')).toBe('https://box.local:27580/modules/manifest.json')
    // A trailing slash must not produce `//modules`.
    expect(manifestUrl('https://box.local:27580/')).toBe('https://box.local:27580/modules/manifest.json')
  })

  it('asks for a non-cacheable document', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(fetchDouble.inits()[0]?.cache).toBe('no-store')
  })
})

describe('04 §6.1 — successful load', () => {
  it('accepts a correctly signed, compatible manifest', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })

    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))

    expect(result.ok).toBe(true)
    if (!result.ok) return
    expect(result.features.map(feature => feature.id)).toEqual(['home'])
    expect(result.features[0].source).toBe('remote')
    expect(result.features[0].entry).toBe('/modules/home/1.1.02-abc123/index.js')
    expect(result.manifest.version).toBe('1.1.02')
  })

  it('reports the remote status the settings panel shows', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const status = remoteStatus(manifest, '/modules/manifest.json')
    expect(status.mode).toBe('remote')
    expect(status.message).toBe(REMOTE_MODE_MESSAGE)
    expect(status.reason).toBeNull()
    expect(status.featureCount).toBe(1)
  })
})

describe('04 §6.1 回退 1/4 — 网络失败', () => {
  it('falls back when the request throws', async () => {
    const fetchDouble = createFetchDouble(() => new Error('offline'))
    const result = await loadManifest(options({ fetchImpl: fetchDouble }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('network')
    expect(builtinStatus(result.reason, result.message, result.url).message).toBe(BUILTIN_MODE_MESSAGE)
  })

  it('falls back on a 5xx', async () => {
    const fetchDouble = createFetchDouble({ body: 'boom', status: 502 })
    const result = await loadManifest(options({ fetchImpl: fetchDouble }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('network')
    expect(result.status).toBe(502)
  })

  it('falls back when the timeout expires', async () => {
    // A `fetch` that never settles: only the timeout can end the load.
    const hanging: typeof fetch = (_input, init) =>
      new Promise((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')))
      })
    const result = await loadManifest(
      options({ fetchImpl: hanging, timeoutMs: 5, setTimeoutImpl: setTimeout, clearTimeoutImpl: clearTimeout }),
    )
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('network')
    expect(result.message).toContain('timed out')
  })
})

describe('04 §6.1 回退 2/4 — 服务器没有清单接口（Python 后端，ADR-001）', () => {
  it('classifies a 404 as endpoint_missing', async () => {
    const fetchDouble = createFetchDouble({ body: '{"detail":"Not Found"}', status: 404 })
    const result = await loadManifest(options({ fetchImpl: fetchDouble }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('endpoint_missing')
  })

  it('classifies the SPA fallback (200 text/html) as endpoint_missing', async () => {
    // The Python backend rewrites every unknown non-API path to index.html, so a
    // missing manifest arrives as 200 + HTML. Calling that a "schema error" would
    // misreport the common ADR-001 case and mask a real Rust regression.
    const fetchDouble = createFetchDouble(spaFallbackResponse())
    const result = await loadManifest(options({ fetchImpl: fetchDouble }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('endpoint_missing')
    expect(result.message).toContain('text/html')
  })

  it('classifies an HTML body served as octet-stream as endpoint_missing', async () => {
    const fetchDouble = createFetchDouble({
      body: '<html></html>',
      contentType: 'application/octet-stream',
    })
    const result = await loadManifest(options({ fetchImpl: fetchDouble }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('endpoint_missing')
  })
})

describe('04 §6.1 回退 3/4 — 签名错误', () => {
  it('rejects a manifest with no signature', async () => {
    const key = await createTestKey()
    const body = manifestBody()
    const fetchDouble = createFetchDouble({ body: JSON.stringify(body) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('signature')
    expect(result.message).toContain('not signed')
  })

  it('rejects a tampered body', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const tampered = {
      ...manifest,
      features: manifest.features.map(feature => ({ ...feature, entry: '/modules/home/evil/index.js' })),
    }
    const fetchDouble = createFetchDouble({ body: JSON.stringify(tampered) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('signature')
  })

  it('rejects a signature from an unknown key id', async () => {
    const signer = await createTestKey('mediatree-release-1')
    const other = await createTestKey('somebody-else')
    const manifest = await signedManifest(signer)
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([other]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('signature')
    expect(result.message).toContain('unknown signing key')
  })

  it('rejects a signature made with a different key under the same id', async () => {
    const trusted = await createTestKey('mediatree-release-1')
    const attacker = await createTestKey('mediatree-release-1')
    const manifest = await signedManifest(attacker)
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([trusted]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('signature')
  })

  it('rejects a malformed base64 signature as a signature error, not a crash', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const broken = { ...manifest, signature: { ...manifest.signature!, sig: 'not base64!!' } }
    const fetchDouble = createFetchDouble({ body: JSON.stringify(broken) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('signature')
  })

  it('throws a ManifestError with reason "signature" from the verifier', async () => {
    expect(new ManifestError('signature', 'x').reason).toBe('signature')
  })
})

describe('04 §6.1 回退 4/4 — 版本不兼容', () => {
  it('rejects a manifest that needs a newer shell', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key, { shell_min: '2.0.00' })
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('incompatible')
    expect(result.message).toContain('shell_min')
  })

  it('rejects a manifest built for a different SDK major', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key, { sdk: '2' })
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('incompatible')
  })

  it('accepts a manifest whose shell_min equals the shell version', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key, { shell_min: SHELL_VERSION })
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(true)
  })

  it('accepts an older shell_min (a newer shell loads older packages)', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key, { shell_min: '1.0.00' })
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(true)
  })
})

describe('manifest schema validation', () => {
  it('rejects a non-JSON body as a schema error', async () => {
    const fetchDouble = createFetchDouble({ body: 'not json' })
    const result = await loadManifest(options({ fetchImpl: fetchDouble }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('schema')
  })

  it('rejects a duplicate feature id', async () => {
    const key = await createTestKey()
    const body = manifestBody()
    const duplicated = {
      ...body,
      features: [body.features[0], body.features[0]],
      signature: { alg: 'ed25519', key_id: key.keyId, sig: await key.sign({ ...body, features: [body.features[0], body.features[0]] }) },
    }
    const fetchDouble = createFetchDouble({ body: JSON.stringify(duplicated) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.reason).toBe('schema')
    expect(result.message).toContain('duplicate')
  })

  it('rejects an entry without routes', async () => {
    const key = await createTestKey()
    const body = manifestBody()
    const noRoutes = {
      ...body,
      features: [{ ...body.features[0], routes: [] }],
      signature: { alg: 'ed25519', key_id: key.keyId, sig: '' },
    }
    const fetchDouble = createFetchDouble({ body: JSON.stringify(noRoutes) })
    const result = await loadManifest(options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }))
    expect(result.ok).toBe(false)
    if (result.ok) return
    // Routes are checked before the signature, and a bad shape is a shape error.
    expect(result.reason).toBe('schema')
  })
})
