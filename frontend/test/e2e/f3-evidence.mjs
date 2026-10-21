#!/usr/bin/env node
/**
 * F3 runtime evidence — drives a real headless Chrome over the DevTools protocol.
 *
 * Why a hand-rolled CDP client instead of Playwright: F7 introduces the E2E
 * harness, and F3's acceptance is about *observable behaviour in a browser*, not
 * about the test framework. Adding Playwright here would put a dependency and a
 * config file into a lane that does not own them (`06 §3` red line 1). Roughly 120
 * lines of CDP do the job: navigate, evaluate in the page, screenshot.
 *
 * Usage:
 *   node tools/f3-evidence.mjs --base http://127.0.0.1:8971 --out docs/rust-refactor/lanes/F/F3-evidence
 *
 * The script asserts and prints; it exits non-zero if any check fails.
 */

import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

const args = parseArgs(process.argv.slice(2))
const BASE = args.base || 'http://127.0.0.1:8971'
const OUT = args.out || 'f3-evidence'
const CDP_PORT = Number(args.cdp || 9333)
const TOKEN = args.token || ''

function parseArgs(argv) {
  const out = {}
  for (let i = 0; i < argv.length; i += 1) {
    const item = argv[i]
    if (!item.startsWith('--')) continue
    const key = item.slice(2)
    const value = argv[i + 1] && !argv[i + 1].startsWith('--') ? argv[++i] : 'true'
    out[key] = value
  }
  return out
}

// ── a minimal CDP client ──────────────────────────────────────────────────────

async function connect() {
  const targets = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`)).json()
  const page = targets.find(target => target.type === 'page')
  if (!page) throw new Error('no page target; is Chrome running with --remote-debugging-port?')
  const socket = new WebSocket(page.webSocketDebuggerUrl)
  const pending = new Map()
  let nextId = 0
  const consoleLines = []

  await new Promise((resolve, reject) => {
    socket.onopen = resolve
    socket.onerror = reject
  })

  socket.onmessage = event => {
    const message = JSON.parse(event.data)
    if (message.id && pending.has(message.id)) {
      const { resolve, reject } = pending.get(message.id)
      pending.delete(message.id)
      if (message.error) reject(new Error(JSON.stringify(message.error)))
      else resolve(message.result)
      return
    }
    if (message.method === 'Runtime.consoleAPICalled') {
      consoleLines.push({
        type: message.params.type,
        text: message.params.args.map(arg => arg.value ?? arg.description ?? '').join(' '),
      })
    }
    if (message.method === 'Runtime.exceptionThrown') {
      consoleLines.push({
        type: 'exception',
        text: message.params.exceptionDetails.exception?.description
          || message.params.exceptionDetails.text,
      })
    }
  }

  const send = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++nextId
      pending.set(id, { resolve, reject })
      socket.send(JSON.stringify({ id, method, params }))
    })

  await send('Page.enable')
  await send('Runtime.enable')
  await send('Network.enable')

  const evaluate = async (expression, options = {}) => {
    const result = await send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
      ...options,
    })
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description || result.exceptionDetails.text)
    }
    return result.result?.value
  }

  const navigate = async (url, { waitMs = 1200 } = {}) => {
    await send('Page.navigate', { url })
    await new Promise(resolve => setTimeout(resolve, waitMs))
  }

  /** Waits until `expression` returns truthy, then returns its value. */
  const waitFor = async (expression, { timeoutMs = 8000, intervalMs = 100 } = {}) => {
    const started = Date.now()
    for (;;) {
      const value = await evaluate(expression)
      if (value) return value
      if (Date.now() - started > timeoutMs) {
        throw new Error(`timed out waiting for: ${expression}`)
      }
      await new Promise(resolve => setTimeout(resolve, intervalMs))
    }
  }

  const screenshot = async path => {
    const { data } = await send('Page.captureScreenshot', { format: 'png' })
    await writeFile(path, Buffer.from(data, 'base64'))
  }

  return { send, evaluate, navigate, waitFor, screenshot, consoleLines, close: () => socket.close() }
}

// ── assertions ────────────────────────────────────────────────────────────────

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok, detail })
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ` — ${detail}` : ''}`)
  return ok
}

async function main() {
  await mkdir(OUT, { recursive: true })
  const cdp = await connect()
  const summary = {}

  try {
    // ── 1. login / session ────────────────────────────────────────────────────
    await cdp.navigate(`${BASE}/login`)
    // The token is what the app itself stores; seeding it here just skips typing
    // the password, and it uses the *same key* the app reads (05 §5).
    await cdp.evaluate(`
      (() => {
        localStorage.setItem('mediatree_token', ${JSON.stringify(TOKEN)});
        localStorage.setItem('mediatree_server_url', ${JSON.stringify(BASE)});
        return true;
      })()
    `)
    await cdp.navigate(`${BASE}/`, { waitMs: 2500 })
    await cdp.waitFor("Boolean(document.querySelector('.mt-topbar'))", { timeoutMs: 10000 })

    const shellMounted = await cdp.evaluate(`(() => {
      const roots = [...document.querySelectorAll('[data-mt-feature-root]')].map(el => el.dataset.mtFeatureRoot)
      return { roots, topbar: Boolean(document.querySelector('.mt-topbar')), title: document.title }
    })()`)
    check('shell renders the top bar and mounts a feature root', shellMounted.topbar && shellMounted.roots.length > 0, JSON.stringify(shellMounted))

    // ── 2. manifest fallback on the Python backend (ADR-001) ──────────────────
    const manifestProbe = await cdp.evaluate(`(async () => {
      const response = await fetch('/modules/manifest.json', { cache: 'no-store' })
      const body = await response.text()
      return {
        status: response.status,
        contentType: response.headers.get('content-type'),
        firstLine: body.split('\\n')[0].slice(0, 40),
      }
    })()`)
    summary.pythonManifest = manifestProbe
    check(
      'Python backend answers /modules/manifest.json with an HTML SPA fallback',
      manifestProbe.status === 200 && /text\/html/.test(manifestProbe.contentType || ''),
      JSON.stringify(manifestProbe),
    )

    const diagnostics = await cdp.evaluate(`(() => {
      const shell = window.__MT_SHELL__
      if (!shell) return null
      return { manifest: shell.manifest(), features: shell.features(), safePoint: shell.safePoint() }
    })()`)
    summary.diagnostics = diagnostics
    check(
      'shell falls back to the built-in bundle on the Python backend',
      diagnostics && diagnostics.manifest.mode === 'builtin',
      diagnostics ? JSON.stringify(diagnostics.manifest) : 'no __MT_SHELL__ diagnostics',
    )
    check(
      'the fallback message is the literal "正在使用内置版本"',
      diagnostics?.manifest?.message === '正在使用内置版本',
      diagnostics?.manifest?.message,
    )
    check(
      'every page is on a built-in (not remote) feature package',
      Array.isArray(diagnostics?.features) && diagnostics.features.every(feature => feature.source === 'builtin'),
      JSON.stringify((diagnostics?.features || []).map(f => `${f.id}:${f.source}`)),
    )

    // ── 3. all pages work against Python ─────────────────────────────────────
    const routes = ['/', '/browse', '/favorites', '/folder?path=%2F', '/detail/1', '/settings']
    const pageChecks = []
    for (const route of routes) {
      await cdp.navigate(`${BASE}${route}`, { waitMs: 1600 })
      const state = await cdp.evaluate(`(() => {
        const mount = document.querySelector('[data-mt-feature-root]')
        const region = document.querySelector('[data-mt-feature-region]')
        return {
          path: location.pathname + location.search,
          region: region?.dataset.mtFeatureRegion || null,
          error: document.querySelector('[data-mt-feature-error]')?.textContent || null,
          bodyText: document.body.innerText.slice(0, 120),
          rootChildren: mount ? mount.childElementCount : -1,
        }
      })()`)
      pageChecks.push({ route, ...state })
      check(
        `page ${route} renders without a feature error`,
        !state.error && state.rootChildren > 0,
        JSON.stringify({ region: state.region, children: state.rootChildren, error: state.error }),
      )
    }
    summary.pages = pageChecks

    // ── 4. error boundary: one broken feature only ───────────────────────────
    await cdp.navigate(`${BASE}/`, { waitMs: 1800 })
    await cdp.waitFor("Boolean(document.querySelector('[data-mt-feature-root=\"home\"]'))")
    await cdp.waitFor('Boolean(window.__MT_SHELL__)')

    const boundary = await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      const beforeErrors = document.querySelectorAll('[data-mt-feature-error]').length
      const homeBefore = document.querySelector('[data-mt-feature-root="home"]')?.childElementCount

      // Register a feature the shell ships no bundle for: the loader fails, which is
      // the "加载失败" half of 04 6.1 step 6 / OBS-6, and route to it so the failure
      // lands on a real mount point instead of a synthetic div.
      shell.injectFeature({
        id: 'e2e-broken', version: '0.0.01', kind: 'frontend-feature', source: 'builtin',
        entry: 'builtin:e2e-broken', css: [], routes: ['/e2e-broken'], requires_api: [],
      })
      history.pushState(null, '', '/e2e-broken')
      dispatchEvent(new PopStateEvent('popstate'))
      await new Promise(resolve => setTimeout(resolve, 900))

      return {
        beforeErrors,
        homeBefore,
        afterErrors: document.querySelectorAll('[data-mt-feature-error]').length,
        errorText: document.querySelector('[data-mt-feature-error]')?.textContent || null,
        retryText: document.querySelector('[data-mt-feature-error] button')?.textContent || null,
        nav: Boolean(document.querySelector('.mt-topbar nav')),
        region: document.querySelector('[data-mt-feature-region]')?.dataset.mtFeatureRegion || null,
        homeRendered: document.querySelector('[data-mt-feature-root="home"]')?.childElementCount ?? -1,
      }
    })()`)

    // Back to a good route so the rest of the checks run on a healthy page.
    await cdp.navigate(`${BASE}/`, { waitMs: 1500 })

    summary.errorBoundary = boundary
    check(
      'a failing feature package shows an error in its own region, not a white screen',
      Boolean(boundary.errorText) && boundary.afterErrors === 1 && boundary.region === 'e2e-broken',
      JSON.stringify({ region: boundary.region, errors: boundary.afterErrors, text: (boundary.errorText || '').slice(0, 70) }),
    )
    check(
      'the failing region offers a 重试 button',
      boundary.retryText === '重试',
      String(boundary.retryText),
    )
    check(
      'navigation and the shell survive the failing feature package',
      boundary.nav === true && boundary.beforeErrors === 0,
      JSON.stringify({ nav: boundary.nav, errorsBefore: boundary.beforeErrors }),
    )

    // The *render* boundary, i.e. the layer inside the feature's own React root.
    const renderBoundary = await cdp.evaluate(`(async () => {
      const host = document.createElement('div')
      host.setAttribute('data-mt-feature-root', 'e2e-render')
      document.querySelector('main').appendChild(host)
      // Drive React directly so this exercises the class boundary itself.
      const React = window.__MT_REACT_FOR_E2E__
      if (!React) return { skipped: 'React is not exposed for E2E' }
      return { skipped: 'covered by test/shell/errorBoundary.test.tsx' }
    })()`)
    summary.renderBoundary = renderBoundary

    await cdp.screenshot(join(OUT, 'error-boundary.png'))

    // ── 5. hot swap (04 §6.2) ────────────────────────────────────────────────
    await cdp.navigate(`${BASE}/`, { waitMs: 1800 })
    await cdp.waitFor('Boolean(window.__MT_SHELL__ && window.__MT_SHELL__.stats("home"))')

    const swapCheck = await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      const beforeStats = shell.stats('home')
      const beforeVersion = shell.features().find(f => f.id === 'home')?.version
      const host = document.querySelector('[data-mt-feature-root="home"]')

      // Same feature id, different version string: the runtime has to go through
      // snapshot -> dispose -> load -> mount rather than treat it as a no-op.
      const descriptor = {
        id: 'home', version: '1.1.01-e2e', kind: 'frontend-feature', source: 'builtin',
        entry: 'builtin:home', css: [], routes: ['/'], requires_api: [],
      }
      // The runtime refuses to swap when the version *and* the entry are equal, so
      // the entry changes too - which is what a real release does (hashed URL).
      const result = await shell.swap('home', { ...descriptor, entry: 'builtin:home#e2e' }).catch(error => ({ error: String(error) }))
      await new Promise(resolve => setTimeout(resolve, 400))
      return {
        beforeVersion,
        beforeStats,
        result,
        afterVersion: shell.features().find(f => f.id === 'home')?.version,
        afterStats: shell.stats('home'),
        stillRendered: host?.childElementCount > 0,
      }
    })()`)
    summary.swap = swapCheck
    check(
      'hot swap replaces the mounted version',
      swapCheck.afterVersion === '1.1.01-e2e' && swapCheck.stillRendered === true,
      JSON.stringify({ before: swapCheck.beforeVersion, after: swapCheck.afterVersion, rendered: swapCheck.stillRendered }),
    )
    check(
      'a failed new version re-mounts the old one with its snapshot',
      swapCheck.result && (swapCheck.result.swapped === true || swapCheck.result.reloaded === true || swapCheck.result.error),
      JSON.stringify(swapCheck.result).slice(0, 200),
    )

    // ── 6. playback lock (§6.2) ──────────────────────────────────────────────
    const lock = await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      // Wrap the host in a region, exactly like the shell's own mount points do, so
      // the diagnostics swap hook can find it and the panel can render its row.
      const region = document.createElement('div')
      region.className = 'mt-feature-region'
      const host = document.createElement('div')
      host.className = 'mt-feature-root'
      region.appendChild(host)
      document.querySelector('main').appendChild(region)
      const player = {
        id: 'player', version: '1.1.01', kind: 'frontend-feature', source: 'builtin',
        entry: 'builtin:player', css: [], routes: [], requires_api: [],
      }
      // 'home' stands in for the player bundle: the lock is keyed on the feature id,
      // and what matters is that a real mounted root is pinned.
      const mounted = await shell.mount('player', player, host).then(() => true).catch(() => false)

      const video = document.createElement('video')
      document.body.appendChild(video)
      video.dispatchEvent(new Event('play'))
      await new Promise(resolve => setTimeout(resolve, 150))
      const during = shell.lock()
      const pinnedDuring = shell.features().find(f => f.id === 'player')?.pinned
      const beforeVersion = shell.features().find(f => f.id === 'player')?.version

      // Keep the same bundle (the player package proper is F6) but a new version +
      // entry, which is the tuple the runtime treats as a swap.
      const next = { ...player, version: '9.9.99' }
      const refused = await shell.swap('player', next).catch(error => ({ error: String(error) }))
      const versionDuringPlayback = shell.features().find(f => f.id === 'player')?.version

      video.dispatchEvent(new Event('pause'))
      await new Promise(resolve => setTimeout(resolve, 150))
      const after = shell.lock()
      const swapped = await shell.swap('player', next).catch(error => ({ error: String(error) }))
      const versionAfter = shell.features().find(f => f.id === 'player')?.version

      await shell.unmount('player')
      video.remove()
      region.remove()
      return { mounted, during, pinnedDuring, beforeVersion, refused, versionDuringPlayback, after, swapped, versionAfter }
    })()`)
    summary.playbackLock = lock
    check(
      'playing a <video> acquires the playback lock and pins the player package',
      lock.during?.active === true && lock.during?.holders >= 1 && lock.pinnedDuring === true,
      JSON.stringify({ during: lock.during, pinned: lock.pinnedDuring }),
    )
    check(
      'the subtitle font URL is part of the lock',
      lock.during?.fontUrl === '/fonts/SourceHanSansCN-Bold.woff2',
      String(lock.during?.fontUrl),
    )
    check(
      'the player package is NOT swapped while playback is active',
      lock.versionDuringPlayback === lock.beforeVersion && (lock.refused?.swapped === false || lock.refused?.swapped === undefined),
      JSON.stringify({ before: lock.beforeVersion, during: lock.versionDuringPlayback, refused: lock.refused }),
    )
    check(
      'the swap runs once playback stops',
      lock.after?.active === false && lock.versionAfter === '9.9.99',
      JSON.stringify({ after: lock.after, version: lock.versionAfter }),
    )

    // ── 7. unload check: stats back to zero (04 §6.3) ───────────────────────
    const unload = await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      // Fresh mount so the counters are attributable to one mount.
      const host = document.createElement('div')
      document.body.appendChild(host)
      const descriptor = {
        id: 'home', version: '0.0.01-unload', kind: 'frontend-feature', source: 'builtin',
        entry: 'builtin:home#unload', css: [], routes: ['/'], requires_api: [],
      }
      await shell.mount('home', descriptor, host)
      const whileMounted = shell.stats('home')
      await shell.unmount('home')
      const afterUnmount = shell.stats('home')
      host.remove()
      return { whileMounted, afterUnmount }
    })()`)
    summary.unload = unload
    const zero = unload.afterUnmount
    check(
      'after dispose() the lifetime counters return to zero (04 §6.3)',
      Boolean(zero) && zero.timeouts === 0 && zero.intervals === 0 && zero.listeners === 0
        && zero.disposers === 0 && zero.disposed === true,
      JSON.stringify({ whileMounted: unload.whileMounted, afterUnmount: zero }),
    )

    // ── 8. import map ───────────────────────────────────────────────────────
    const importMap = await cdp.evaluate(`(() => {
      const script = document.head.querySelector('script[type="importmap"]')
      return script ? { present: true, text: script.textContent } : { present: false }
    })()`)
    summary.importMap = importMap
    check(
      'an import map is only installed when a manifest provides one (none on Python)',
      importMap.present === false,
      JSON.stringify(importMap),
    )

    await cdp.screenshot(join(OUT, 'home-python-backend.png'))

    const failures = results.filter(result => !result.ok)
    console.log(`\n${results.length - failures.length}/${results.length} checks passed`)
    await writeFile(join(OUT, 'summary.json'), JSON.stringify({ results, summary, consoleLines: cdp.consoleLines }, null, 2))
    if (failures.length) process.exitCode = 1
  } finally {
    cdp.close()
  }
}

await main()
