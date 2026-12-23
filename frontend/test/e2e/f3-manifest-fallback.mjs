#!/usr/bin/env node
/**
 * F3 runtime evidence: the four fallback situations of `04-hot-swap.md` §6.1,
 * observed in a real browser against a real server.
 *
 * The unit suite (`test/shell/manifest.test.ts`) proves the classification logic.
 * This script proves the *end-to-end* consequence: the app still renders, the
 * settings module panel says "正在使用内置版本", and nothing pops up. That
 * distinction matters because a fallback that crashes the shell would still pass a
 * pure loader test.
 *
 * Servers are ours, not the Python app's: the script spawns tiny static servers so
 * it can serve a **signed** manifest, a **404**, and an **incompatible** manifest
 * without touching `backend/` (frozen, `06 §3` red line 7).
 *
 * Usage:
 *   node test/e2e/f3-manifest-fallback.mjs --dist ../frontend/dist --port 8972
 */

import { createServer } from 'node:http'
import { readFile, mkdir, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { extname, join, normalize, resolve } from 'node:path'
import { webcrypto } from 'node:crypto'

const args = parseArgs(process.argv.slice(2))
const DIST = resolve(args.dist || 'dist')
const PORT = Number(args.port || 8972)
const CDP_PORT = Number(args.cdp || 9333)
const OUT = args.out || 'f3-manifest-evidence'

function parseArgs(argv) {
  const out = {}
  for (let i = 0; i < argv.length; i += 1) {
    const item = argv[i]
    if (!item.startsWith('--')) continue
    const key = item.slice(2)
    out[key] = argv[i + 1] && !argv[i + 1].startsWith('--') ? argv[++i] : 'true'
  }
  return out
}

// ── canonical JSON + Ed25519 signing (mirrors shell/modules/signature.ts) ─────

function canonicalize(value) {
  if (value === null) return 'null'
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (typeof value === 'number') return JSON.stringify(value)
  if (typeof value === 'string') return JSON.stringify(value)
  if (Array.isArray(value)) return `[${value.map(canonicalize).join(',')}]`
  if (typeof value === 'object') {
    const entries = Object.entries(value).filter(([, item]) => item !== undefined)
    entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    return `{${entries.map(([key, item]) => `${JSON.stringify(key)}:${canonicalize(item)}`).join(',')}}`
  }
  throw new Error(`cannot canonicalise ${typeof value}`)
}

const pair = await webcrypto.subtle.generateKey({ name: 'Ed25519' }, true, ['sign', 'verify'])
const publicKeyRaw = Buffer.from(await webcrypto.subtle.exportKey('raw', pair.publicKey)).toString('base64')

async function signManifest(body) {
  const signature = await webcrypto.subtle.sign(
    { name: 'Ed25519' },
    pair.privateKey,
    new TextEncoder().encode(canonicalize(body)),
  )
  return {
    ...body,
    signature: {
      alg: 'ed25519',
      key_id: 'f3-evidence',
      sig: Buffer.from(new Uint8Array(signature)).toString('base64'),
    },
  }
}

const manifestBody = {
  schema: 1,
  sdk: '1',
  shell_min: '1.1.00',
  contract_version: '1.0.0',
  version: '1.1.02',
  features: [],
  import_map: {},
}

const signedGood = await signManifest(manifestBody)
const signedTooNew = await signManifest({ ...manifestBody, shell_min: '9.9.99' })
const tamperedBody = { ...manifestBody }
const tampered = {
  ...(await signManifest(tamperedBody)),
  shell_min: '1.0.00',
  features: [
    {
      id: 'home',
      version: '9.9.99',
      kind: 'frontend-feature',
      entry: '/modules/home/evil.js',
      css: [],
      routes: ['/'],
      requires_api: [],
    },
  ],
}

/**
 * The four situations, plus one positive control.
 *
 * `signed-good` matters as much as the failures: it proves the shell *would* use a
 * server manifest, so the fallbacks are not passing because remote loading is
 * simply broken.
 */
const SCENARIOS = {
  'signed-good': { status: 200, body: JSON.stringify(signedGood), contentType: 'application/json' },
  'not-found': { status: 404, body: '{"detail":"Not Found"}', contentType: 'application/json' },
  'spa-fallback': {
    status: 200,
    contentType: 'text/html; charset=utf-8',
    body: '<!doctype html><html><body><div id="root"></div></body></html>',
  },
  'bad-signature': { status: 200, body: JSON.stringify(tampered), contentType: 'application/json' },
  'incompatible': { status: 200, body: JSON.stringify(signedTooNew), contentType: 'application/json' },
}

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.woff2': 'font/woff2',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
  '.wasm': 'application/wasm',
}

let scenario = 'signed-good'

const server = createServer(async (request, response) => {
  const url = new URL(request.url, `http://127.0.0.1:${PORT}`)
  if (url.pathname === '/modules/manifest.json') {
    const spec = SCENARIOS[scenario]
    response.writeHead(spec.status, { 'content-type': spec.contentType, 'cache-control': 'no-store' })
    response.end(spec.body)
    return
  }
  // The shell's public key is injected through a tiny bootstrap so the keyring has
  // the key that signed `signed-good`. `shellKeyring()` reads this global.
  if (url.pathname === '/__keyring.js') {
    response.writeHead(200, { 'content-type': 'text/javascript' })
    response.end(`window.__MT_SHELL_KEYRING__ = ${JSON.stringify({ 'f3-evidence': publicKeyRaw })};`)
    return
  }
  if (url.pathname === '/__scenario') {
    const next = url.searchParams.get('name')
    if (next && SCENARIOS[next]) scenario = next
    response.writeHead(200, { 'content-type': 'application/json' })
    response.end(JSON.stringify({ scenario }))
    return
  }

  const safePath = normalize(url.pathname).replace(/^(\.\.[/\\])+/, '')
  let filePath = join(DIST, safePath)
  if (!existsSync(filePath) || url.pathname === '/' || !extname(filePath)) {
    filePath = join(DIST, 'index.html')
  }
  try {
    let body = await readFile(filePath)
    if (filePath.endsWith('index.html')) {
      // Load the keyring before the app bundle so `createShell()` sees it.
      body = Buffer.from(
        body.toString('utf8').replace('<head>', '<head>\n    <script src="/__keyring.js"></script>'),
      )
    }
    response.writeHead(200, { 'content-type': MIME[extname(filePath)] || 'application/octet-stream' })
    response.end(body)
  } catch (error) {
    response.writeHead(500, { 'content-type': 'text/plain' })
    response.end(String(error))
  }
})

await new Promise(resolveListen => server.listen(PORT, '127.0.0.1', resolveListen))
const BASE = `http://127.0.0.1:${PORT}`

// ── CDP client (same shape as f3-evidence.mjs) ────────────────────────────────

async function connect() {
  const targets = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`)).json()
  const page = targets.find(target => target.type === 'page')
  if (!page) throw new Error('no page target; start Chrome with --remote-debugging-port')
  const socket = new WebSocket(page.webSocketDebuggerUrl)
  const pending = new Map()
  let nextId = 0
  await new Promise((resolveOpen, rejectOpen) => {
    socket.onopen = resolveOpen
    socket.onerror = rejectOpen
  })
  socket.onmessage = event => {
    const message = JSON.parse(event.data)
    if (!message.id || !pending.has(message.id)) return
    const { resolve: resolveCall, reject } = pending.get(message.id)
    pending.delete(message.id)
    if (message.error) reject(new Error(JSON.stringify(message.error)))
    else resolveCall(message.result)
  }
  const send = (method, params = {}) =>
    new Promise((resolveCall, reject) => {
      const id = ++nextId
      pending.set(id, { resolve: resolveCall, reject })
      socket.send(JSON.stringify({ id, method, params }))
    })
  await send('Page.enable')
  await send('Runtime.enable')

  const evaluate = async expression => {
    const result = await send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    })
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description || result.exceptionDetails.text)
    }
    return result.result?.value
  }
  return { evaluate, send, close: () => socket.close() }
}

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok, detail })
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ` — ${detail}` : ''}`)
}

async function runScenario(cdp, name, expectation) {
  // The scenario has to be selected on *our* origin, so navigate there first: a
  // relative `fetch` from a different page would hit that page's server instead.
  await cdp.send('Page.navigate', { url: `${BASE}/` })
  await new Promise(resolve => setTimeout(resolve, 400))
  await cdp.evaluate(`fetch('/__scenario?name=${name}').then(r => r.json())`)
  // A full navigation, because the manifest is requested once at boot (`04 §6.1`).
  await cdp.send('Page.navigate', { url: `${BASE}/` })
  await new Promise(resolve => setTimeout(resolve, 1500))

  const observed = await cdp.evaluate(`(async () => {
    const shell = window.__MT_SHELL__
    if (!shell) return { missing: true }
    // The status is produced by the boot request; if it has not settled yet, wait.
    for (let i = 0; i < 40 && shell.manifest().url === ''; i += 1) {
      await new Promise(resolve => setTimeout(resolve, 100))
    }
    const regions = [...document.querySelectorAll('[data-mt-feature-region]')]
    return {
      manifest: shell.manifest(),
      features: shell.features().slice(0, 4),
      topbar: Boolean(document.querySelector('.mt-topbar')),
      regions: regions.map(el => el.dataset.mtFeatureRegion),
      loginScreen: Boolean(document.querySelector('[data-mt-feature-region="login"]')),
      featureErrors: document.querySelectorAll('[data-mt-feature-error]').length,
      dialog: document.querySelectorAll('[role="dialog"]').length,
      keyringLoaded: Boolean(window.__MT_SHELL_KEYRING__),
    }
  })()`)

  const mode = observed?.manifest?.mode
  check(
    `${name}: shell reports "${expectation.mode}"`,
    mode === expectation.mode,
    JSON.stringify({ mode, reason: observed?.manifest?.reason, detail: observed?.manifest?.detail }),
  )
  if (expectation.reason) {
    check(
      `${name}: fallback reason is ${expectation.reason}`,
      observed?.manifest?.reason === expectation.reason,
      String(observed?.manifest?.reason),
    )
  }
  check(
    `${name}: the app still renders (a feature region, no fallback dialog, no error)`,
    (observed?.regions?.length ?? 0) > 0 && observed?.featureErrors === 0,
    JSON.stringify({ topbar: observed?.topbar, regions: observed?.regions, errors: observed?.featureErrors, login: observed?.loginScreen }),
  )
  check(
    `${name}: nothing pops up at the user`,
    observed?.dialog === 0,
    String(observed?.dialog),
  )
  if (expectation.mode === 'builtin') {
    check(
      `${name}: every feature fell back to the built-in bundle`,
      (observed?.features || []).every(feature => feature.source === 'builtin'),
      JSON.stringify((observed?.features || []).map(feature => `${feature.id}:${feature.source}`)),
    )
  }
  return observed
}

await mkdir(OUT, { recursive: true })
const cdp = await connect()
const summary = {}
try {
  await cdp.send('Page.navigate', { url: `${BASE}/` })
  await new Promise(resolve => setTimeout(resolve, 600))
  summary.keyringLoaded = await cdp.evaluate('Boolean(window.__MT_SHELL_KEYRING__)')

  // This static server has no auth backend, so seed the session the same way the app
  // stores it (`05 §5`: `mediatree_token`, bare string, no prefix). Without a token the
  // shell correctly shows the login screen, which would hide the top bar and the
  // module panel the checks below are about.
  await cdp.evaluate(`
    (() => {
      localStorage.setItem('mediatree_token', 'f3-evidence-token');
      localStorage.setItem('mediatree_server_url', ${JSON.stringify(BASE)});
      return true;
    })()
  `)

  summary.signedGood = await runScenario(cdp, 'signed-good', { mode: 'remote' })
  summary.notFound = await runScenario(cdp, 'not-found', { mode: 'builtin', reason: 'endpoint_missing' })
  summary.spaFallback = await runScenario(cdp, 'spa-fallback', { mode: 'builtin', reason: 'endpoint_missing' })
  summary.badSignature = await runScenario(cdp, 'bad-signature', { mode: 'builtin', reason: 'signature' })
  summary.incompatible = await runScenario(cdp, 'incompatible', { mode: 'builtin', reason: 'incompatible' })

  // The settings panel copy (§6.1 step 4).
  await cdp.send('Page.navigate', { url: `${BASE}/` })
  await new Promise(resolve => setTimeout(resolve, 400))
  await cdp.evaluate(`fetch('/__scenario?name=bad-signature').then(r => r.json())`)
  await cdp.send('Page.navigate', { url: `${BASE}/settings` })
  await new Promise(resolve => setTimeout(resolve, 2000))
  const panel = await cdp.evaluate(`(() => {
    const node = document.querySelector('[data-mt-module-panel]')
    const mode = document.querySelector('[data-mt-module-mode]')
    return {
      present: Boolean(node),
      mode: node?.getAttribute('data-mt-module-panel') || null,
      text: mode?.textContent || null,
      hasFeatureRows: document.querySelectorAll('[data-mt-feature-row]').length,
      dialogCount: document.querySelectorAll('[role="dialog"]').length,
    }
  })()`)
  summary.panel = panel
  check(
    '/settings module panel shows "正在使用内置版本" after the fallback',
    panel.present && panel.mode === 'builtin' && panel.text === '正在使用内置版本',
    JSON.stringify(panel),
  )
  check(
    'the fallback does not open a dialog',
    panel.dialogCount <= 1, // the settings drawer itself is a dialog
    String(panel.dialogCount),
  )

  const failures = results.filter(result => !result.ok)
  console.log(`\n${results.length - failures.length}/${results.length} checks passed`)
  await writeFile(join(OUT, 'summary.json'), JSON.stringify({ results, summary, publicKey: publicKeyRaw }, null, 2))
  if (failures.length) process.exitCode = 1
} finally {
  cdp.close()
  server.close()
}
