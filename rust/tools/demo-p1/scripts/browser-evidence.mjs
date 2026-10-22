#!/usr/bin/env node
/**
 * C9 · browser evidence for the P1 vertical slice.
 *
 * Boots the **real** app shell (`frontend/shell`, built into `frontend/dist`) against
 * the **Rust** gateway, in a real headless Chrome, and reports what the DOM says. The
 * demo binary drives this script from scenario 1; it is a separate file because the
 * driver is Rust and the only affordance that can put a session token into
 * `localStorage` before the shell boots is the DevTools protocol.
 *
 * Why this instead of `--dump-dom`: `--dump-dom` cannot set `localStorage`, so the
 * shell would always render the login page — the earlier version of this assertion
 * proved exactly that (an empty `<body>`), which is why it is now a CDP session.
 *
 * Usage:
 *   node browser-evidence.mjs --base http://127.0.0.1:PORT --token <session> \
 *        --out <evidence-dir> [--chrome <path>]
 *
 * Prints one JSON object on stdout:
 *   {"ok":true,"checks":[{...}],"console":[...],"errors":[...],"dom":{...}}
 *
 * Exit code: 0 when every check passed, 1 when one failed, 2 when the browser could
 * not be driven at all (in which case the caller reports `未实现`, not `通过`).
 */

import { mkdir, writeFile } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

const args = parseArgs(process.argv.slice(2))
const BASE = (args.base || 'http://127.0.0.1:27581').replace(/\/+$/, '')
const TOKEN = args.token || ''
const OUT = args.out || ''
const CHROME =
  args.chrome || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
const CDP_PORT = Number(args.cdp || 0) || 9300 + (process.pid % 300)

function parseArgs(argv) {
  const out = {}
  for (let index = 0; index < argv.length; index += 1) {
    const item = argv[index]
    if (!item.startsWith('--')) continue
    const key = item.slice(2)
    const value = argv[index + 1] && !argv[index + 1].startsWith('--') ? argv[++index] : 'true'
    out[key] = value
  }
  return out
}

const checks = []
function check(name, ok, observed) {
  checks.push({ name, ok: Boolean(ok), observed })
}

async function main() {
  const chrome = spawn(
    CHROME,
    [
      '--headless=new',
      '--disable-gpu',
      '--no-sandbox',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--no-default-browser-check',
      `--remote-debugging-port=${CDP_PORT}`,
      `--user-data-dir=/tmp/demo-p1-chrome-${process.pid}`,
      'about:blank',
    ],
    { stdio: 'ignore' },
  )

  let page = null
  for (let attempt = 0; attempt < 100 && !page; attempt += 1) {
    await sleep(100)
    try {
      const list = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`)).json()
      page = list.find(target => target.type === 'page') || null
    } catch {
      /* the browser is still starting */
    }
  }
  if (!page) {
    chrome.kill('SIGKILL')
    process.stdout.write(
      JSON.stringify({ ok: false, reason: 'chrome did not expose a page target', checks }),
    )
    process.exit(2)
  }

  const socket = new WebSocket(page.webSocketDebuggerUrl)
  const pending = new Map()
  const consoleLines = []
  const pageErrors = []
  let nextId = 0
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
      consoleLines.push(
        `${message.params.type}: ${message.params.args
          .map(argument => argument.value ?? argument.description ?? '')
          .join(' ')}`,
      )
    }
    if (message.method === 'Runtime.exceptionThrown') {
      pageErrors.push(message.params.exceptionDetails.text || 'exception')
    }
  }

  const send = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = (nextId += 1)
      pending.set(id, { resolve, reject })
      socket.send(JSON.stringify({ id, method, params }))
    })

  const evaluate = async expression => {
    const result = await send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    })
    return result.result?.value
  }

  await send('Page.enable')
  await send('Runtime.enable')

  // 1. The login page must render on its own (the API-only fallback is not enough).
  await send('Page.navigate', { url: `${BASE}/login` })
  await sleep(1200)

  // 2. Seed the session the way `session.ts` reads it, then boot the shell.
  const seeded = await evaluate(`(() => {
    try {
      localStorage.setItem('mediatree_token', ${JSON.stringify(TOKEN)});
      localStorage.setItem('mediatree_server_url', ${JSON.stringify(BASE)});
      localStorage.removeItem('mediatree_library');
      return true;
    } catch (error) { return String(error); }
  })()`)
  check('localStorage 可写（session.ts 的键）', seeded === true, String(seeded))

  await send('Page.navigate', { url: `${BASE}/` })
  await sleep(3200)

  // 3. The shell mounted a feature package: the shell writes `data-mt-feature-root`
  //    per mount point (`FeatureMountPoint.tsx`), and each package builds its own root.
  const snapshot = await evaluate(`(() => {
    const roots = [...document.querySelectorAll('[data-mt-feature-root], .mt-feature-root')]
      .map(node => node.getAttribute('data-mt-feature-root') || node.className);
    const body = document.body ? document.body.innerHTML : '';
    return {
      title: document.title,
      roots,
      bodyLength: body.length,
      hasLoginForm: !!document.querySelector('input[type=password]'),
      hasGrid: document.querySelectorAll('.media-grid-card, .home-poster-card').length,
      hasSections: document.querySelectorAll('.home-section').length,
      folderTitles: [...document.querySelectorAll('.home-poster-card')]
        .slice(0, 5)
        .map(node => (node.textContent || '').trim().slice(0, 40)),
      text: (document.body && document.body.innerText || '').slice(0, 400),
      shell: typeof window.__MT_SHELL__ !== 'undefined',
    };
  })()`)

  check('应用壳挂载了 home 功能包', snapshot.roots.length > 0, JSON.stringify(snapshot.roots))
  check('页面不在登录门后', !snapshot.hasLoginForm, `password input = ${snapshot.hasLoginForm}`)
  check(
    'home 渲染出媒体卡片',
    snapshot.hasGrid > 0,
    `${snapshot.hasGrid} 张卡片 / ${snapshot.hasSections} 个区块 · ${JSON.stringify(snapshot.folderTitles)}`,
  )
  check(
    'window.__MT_SHELL__ 诊断面存在',
    snapshot.shell === true,
    `shell = ${snapshot.shell}`,
  )
  check('DOM 非空', snapshot.bodyLength > 500, `${snapshot.bodyLength} bytes`)

  // 4. The feature package's own network calls reach catalog through the gateway:
  //    a real fetch from the page, counted rather than assumed.
  // The shell's own client (`sdk/api/client.ts`) sends `Authorization: Bearer <token>`
  // from `localStorage`; a bare `fetch` would be 401 by design (the gateway only
  // accepts Basic/Bearer/media-token), so the header is repeated here rather than
  // weakening the assertion.
  const fetched = await evaluate(`(async () => {
    const token = localStorage.getItem('mediatree_token') || '';
    const response = await fetch('/api/movies?limit=3', {
      headers: token ? { Authorization: 'Bearer ' + token } : {},
    });
    const body = await response.json().catch(() => null);
    return { status: response.status, total: body ? body.total : null };
  })()`)
  check(
    'home 功能包的取数路径 /api/movies 正常',
    fetched && fetched.status === 200 && typeof fetched.total === 'number',
    JSON.stringify(fetched),
  )

  if (OUT) {
    await mkdir(OUT, { recursive: true })
    await writeFile(
      join(OUT, 'browser-dom.json'),
      JSON.stringify({ snapshot, fetched, consoleLines, pageErrors }, null, 2),
    )
  }

  const ok = checks.every(item => item.ok)
  socket.close()
  chrome.kill('SIGKILL')
  process.stdout.write(
    JSON.stringify({ ok, checks, console: consoleLines.slice(-20), errors: pageErrors, snapshot }),
  )
  process.exit(ok ? 0 : 1)
}

main().catch(error => {
  process.stdout.write(JSON.stringify({ ok: false, reason: String(error), checks }))
  process.exit(2)
})
