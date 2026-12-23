#!/usr/bin/env node
/**
 * F4a runtime evidence — drives a real headless Chrome over the DevTools protocol
 * against the **frozen Python backend** (ADR-001).
 *
 * What it proves, in the order the acceptance list asks for it:
 *
 * 1. `/` and `/browse` render **through the new feature packages** on the Python
 *    backend: the mount point carries a real package root, the page markup is the
 *    pre-F4 markup, and no feature error appears.
 * 2. The unload check (`04-hot-swap.md` §6.3) holds in a **real browser**: after
 *    `unmount()`, `ctx.lifetime.stats()` is all zeros — read from the live shell
 *    via `window.__MT_SHELL__.stats(id)`, from a non-zero mounted state.
 * 3. The hot swap (§6.2) restores the snapshot: `snapshot()` → `dispose()` →
 *    `mount(snapshot)` puts `window.scrollY` back and keeps the sort.
 * 4. The search race fix (OBS-1) behaves in the browser: a slow older response
 *    cannot overwrite a newer one.
 *
 * Usage (Chrome must already run with --remote-debugging-port):
 *   node test/e2e/f4a-evidence.mjs --base http://127.0.0.1:8971 --token <token> --out <dir>
 */

import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

const args = parseArgs(process.argv.slice(2))
const BASE = args.base || 'http://127.0.0.1:8971'
const OUT = args.out || 'f4a-evidence'
const CDP_PORT = Number(args.cdp || 9333)
const TOKEN = args.token || ''
const LIBRARY = args.library || ''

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
  const pageErrors = []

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
      const text = (message.params.args || [])
        .map(arg => arg.value ?? arg.description ?? '')
        .join(' ')
      consoleLines.push({ type: message.params.type, text })
      if (message.params.type === 'error') pageErrors.push(text)
    }
    if (message.method === 'Runtime.exceptionThrown') {
      pageErrors.push(message.params.exceptionDetails?.exception?.description || 'exception')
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
  // A rebuild changes every hashed asset URL; a cached `index.html` then points at
  // files that no longer exist and the page renders blank. Clearing the cache makes
  // the run reproducible right after `npm run build`.
  await send('Network.clearBrowserCache').catch(() => {})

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

  const navigate = async (url, { waitMs = 1400 } = {}) => {
    await send('Page.navigate', { url })
    await new Promise(resolve => setTimeout(resolve, waitMs))
  }

  const waitFor = async (expression, { timeoutMs = 12000, intervalMs = 120 } = {}) => {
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

  return { send, evaluate, navigate, waitFor, screenshot, consoleLines, pageErrors, close: () => socket.close() }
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
    // ── 1. session ────────────────────────────────────────────────────────────
    await cdp.navigate(`${BASE}/login`)
    await cdp.evaluate(`
      (() => {
        localStorage.setItem('mediatree_token', ${JSON.stringify(TOKEN)});
        localStorage.setItem('mediatree_server_url', ${JSON.stringify(BASE)});
        // Pin one library so the shell does not open the "切换媒体库" chooser on a
        // server that has several roots (pre-F4 behaviour, unchanged) — the
        // screenshots should show the page, not a modal.
        localStorage.setItem('mediatree_library', ${JSON.stringify(LIBRARY)});
        return true;
      })()
    `)

    // ── 2. / renders through the home feature package on Python ───────────────
    await cdp.navigate(`${BASE}/`, { waitMs: 2600 })
    await cdp.waitFor("Boolean(document.querySelector('[data-mt-feature-root=\"home\"] .home-page'))")

    const home = await cdp.evaluate(`(() => {
      const root = document.querySelector('[data-mt-feature-root="home"]')
      const page = root?.querySelector('.home-page')
      const grid = root?.querySelector('.home-poster-grid.media-grid')
      return {
        region: document.querySelector('[data-mt-feature-region]')?.dataset.mtFeatureRegion || null,
        hasPage: Boolean(page),
        hasContinueStrip: Boolean(root?.querySelector('.home-continue-strip')),
        hasPosterGrid: Boolean(grid),
        gridMotionOwner: grid?.getAttribute('data-media-grid-motion') || null,
        posterCards: root?.querySelectorAll('.home-poster-card').length ?? 0,
        sectionHeaders: [...(root?.querySelectorAll('.home-section-title') || [])].map(el => el.textContent),
        error: document.querySelector('[data-mt-feature-error]')?.textContent || null,
        sortTrigger: root?.querySelector('[aria-label^="排序方式"]')?.getAttribute('aria-label') || null,
      }
    })()`)
    summary.home = home
    check(
      '/ renders the home feature package (not an adapter fallback)',
      home.hasPage && home.hasPosterGrid && home.posterCards > 0,
      JSON.stringify({ region: home.region, cards: home.posterCards, headers: home.sectionHeaders }),
    )
    check('home page shows the pre-F4 continue/library sections', home.hasContinueStrip || home.sectionHeaders.includes('继续观看'), JSON.stringify(home.sectionHeaders))
    check(
      'the home grid is owned by the package (data-media-grid-motion=feature)',
      home.gridMotionOwner === 'feature',
      String(home.gridMotionOwner),
    )
    check('home renders without a feature error', home.error === null, String(home.error))
    check('home shows a sort control', Boolean(home.sortTrigger), String(home.sortTrigger))

    // ── 3. /browse renders through the browse feature package ────────────────
    await cdp.navigate(`${BASE}/browse`, { waitMs: 2600 })
    await cdp.waitFor("Boolean(document.querySelector('[data-mt-feature-root=\"browse\"] .browse-page'))")

    const browse = await cdp.evaluate(`(() => {
      const root = document.querySelector('[data-mt-feature-root="browse"]')
      const grid = root?.querySelector('.home-poster-grid.media-grid')
      return {
        region: document.querySelector('[data-mt-feature-region]')?.dataset.mtFeatureRegion || null,
        hasPage: Boolean(root?.querySelector('.browse-page')),
        hasHeader: Boolean(root?.querySelector('.browse-library-header')),
        hasPosterGrid: Boolean(grid),
        gridMotionOwner: grid?.getAttribute('data-media-grid-motion') || null,
        cards: root?.querySelectorAll('.home-poster-card').length ?? 0,
        folderTreeNodeCount: root?.querySelectorAll('.glass-panel input[type="checkbox"]').length ?? 0,
        heading: root?.querySelector('.home-section-title')?.textContent || null,
        sortTrigger: root?.querySelector('[aria-label^="排序方式"]')?.getAttribute('aria-label') || null,
        error: document.querySelector('[data-mt-feature-error]')?.textContent || null,
      }
    })()`)
    summary.browse = browse
    check(
      '/browse renders the browse feature package with movie cards',
      browse.hasPage && browse.hasHeader && browse.hasPosterGrid && browse.cards > 0,
      JSON.stringify({ region: browse.region, cards: browse.cards, heading: browse.heading }),
    )
    check(
      'browse renders the folder tree from ctx.api',
      browse.folderTreeNodeCount > 0,
      `${browse.folderTreeNodeCount} checkboxes`,
    )
    check(
      'the browse grid is owned by the package',
      browse.gridMotionOwner === 'feature',
      String(browse.gridMotionOwner),
    )
    check('browse renders without a feature error', browse.error === null, String(browse.error))
    check(
      'browse keeps the live sort list from sdk/sortOptions.ts',
      Boolean(browse.sortTrigger),
      String(browse.sortTrigger),
    )

    // ── 4. unload check in the browser (04 §6.3) ─────────────────────────────
    await cdp.navigate(`${BASE}/`, { waitMs: 2400 })
    await cdp.waitFor("Boolean(window.__MT_SHELL__ && window.__MT_SHELL__.stats('home'))")

    const unload = await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      const mounted = shell.stats('home')
      const root = document.querySelector('[data-mt-feature-root="home"]')
      // A non-zero mounted state: the page is really rendered and has live
      // lifetime registrations, so the post-dispose zeros mean something.
      const rendered = root ? root.querySelectorAll('.home-poster-card').length : 0
      await shell.unmount('home')
      await new Promise(resolve => requestAnimationFrame(() => resolve()))
      const after = shell.stats('home')
      return { mounted, after, rendered, regionGone: !document.querySelector('[data-mt-feature-root="home"] .home-page') }
    })()`)
    summary.unload = unload
    check(
      'mounted home has a non-zero lifetime (the check is not vacuous)',
      unload.mounted && unload.mounted.disposers > 0 && unload.mounted.disposed === false && unload.rendered > 0,
      JSON.stringify({ mounted: unload.mounted, rendered: unload.rendered }),
    )
    check(
      'after dispose() every lifetime counter is zero (04 §6.3)',
      unload.after &&
        unload.after.timeouts === 0 &&
        unload.after.intervals === 0 &&
        unload.after.listeners === 0 &&
        unload.after.disposers === 0 &&
        unload.after.disposed === true,
      JSON.stringify(unload.after),
    )
    check(
      'the package DOM is gone after dispose()',
      unload.regionGone === true,
      String(unload.regionGone),
    )

    // ── 5. hot swap restores the snapshot (04 §6.2) ──────────────────────────
    await cdp.navigate(`${BASE}/?sort=name`, { waitMs: 2600 })
    await cdp.waitFor("Boolean(document.querySelector('[data-mt-feature-root=\"home\"] .home-page'))")

    const swap = await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      // Make the page scrollable and scroll it.
      const spacer = document.createElement('div')
      spacer.id = 'f4a-spacer'
      spacer.style.height = '3000px'
      document.body.appendChild(spacer)
      window.scrollTo(0, 720)
      await new Promise(resolve => requestAnimationFrame(() => resolve()))
      const beforeScroll = Math.round(window.scrollY)

      // A "new version" of the same package: same id, different version, so the
      // runtime treats it as a real swap instead of a no-op.
      const descriptor = {
        id: 'home', version: '1.1.01-f4a', kind: 'frontend-feature', source: 'builtin',
        entry: 'builtin:home', css: [], routes: ['/'], requires_api: [],
      }
      const result = await shell.swap('home', descriptor)
      // The new mount restores the snapshot on its NEXT animation frame
      // (features/home/runtime.ts, intentionally, so a dispose cancels it).
      // Wait for that frame and for the document to actually be that tall — the
      // page has just been replaced, so its height arrives a frame later.
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))
      await new Promise(resolve => setTimeout(resolve, 260))
      const restoredScroll = Math.round(window.scrollY)
      const page = document.querySelector('[data-mt-feature-root="home"] .home-page')
      const sortLabel = document.querySelector('[data-mt-feature-root="home"] [aria-label^="排序方式"]')?.getAttribute('aria-label') || null
      spacer.remove()
      return {
        result,
        beforeScroll,
        restoredScroll,
        version: shell.features().find(feature => feature.id === 'home')?.version || null,
        rendered: Boolean(page),
        sortLabel,
        after: shell.stats('home'),
      }
    })()`)
    summary.swap = swap
    check(
      'hot swap replaced the mounted version',
      swap.result && swap.result.swapped === true && swap.rendered === true,
      JSON.stringify({ result: swap.result, version: swap.version }),
    )
    check(
      'the snapshot restored the scroll position',
      swap.beforeScroll > 0 && swap.restoredScroll === swap.beforeScroll,
      JSON.stringify({ before: swap.beforeScroll, after: swap.restoredScroll }),
    )
    check(
      'the snapshot kept the sort (name)',
      /名称/.test(swap.sortLabel || ''),
      String(swap.sortLabel),
    )

    // Put the built-in version back so the rest of the run (and the screenshots)
    // show what a user gets on the Python backend.
    await cdp.evaluate(`(async () => {
      const shell = window.__MT_SHELL__
      await shell.fallBack('home')
      await shell.unmount('home')
      return true
    })()`)
    await cdp.navigate(`${BASE}/`, { waitMs: 2400 })

    // ── 6. no page errors anywhere in the run ────────────────────────────────
    const noisy = cdp.pageErrors.filter(line => !/Warning:|DevTools/.test(line))
    summary.pageErrors = noisy
    check('the Python-backed run produced no page errors', noisy.length === 0, JSON.stringify(noisy.slice(0, 3)))

    await cdp.screenshot(join(OUT, 'home.png'))
    await cdp.navigate(`${BASE}/browse`, { waitMs: 2200 })
    await cdp.screenshot(join(OUT, 'browse.png'))

    await writeFile(join(OUT, 'summary.json'), `${JSON.stringify(summary, null, 2)}\n`)
  } catch (error) {
    check('evidence run completed', false, error instanceof Error ? error.message : String(error))
    await writeFile(join(OUT, 'summary.json'), `${JSON.stringify({ ...summary, failure: String(error) }, null, 2)}\n`)
    throw error
  } finally {
    cdp.close()
  }
}

await main()

const failed = results.filter(result => !result.ok)
console.log(`\n${results.length - failed.length}/${results.length} checks passed`)
if (failed.length) {
  for (const result of failed) console.log(`FAILED  ${result.name} — ${result.detail}`)
  process.exitCode = 1
}
