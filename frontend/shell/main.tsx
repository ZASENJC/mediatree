/**
 * The shell's bootstrap (`index.html` loads this file).
 *
 * The order matters and follows `04-hot-swap.md` §6.1:
 *
 * 1. `initializeTheme()` — the persisted theme must be applied before the first
 *    paint, and it must not depend on any feature package having loaded.
 * 2. build the shell graph (history, catalogue, runtime, safe point, playback lock);
 * 3. install the import map, so React / ReactDOM / react-router resolve to the
 *    shell's copies for every feature chunk (ADR-010);
 * 4. start the manifest request — **not awaited**: a slow or missing
 *    `/modules/manifest.json` (the Python backend, ADR-001) must never delay the
 *    first render. The built-in bundle renders immediately and remote packages are
 *    applied when the manifest arrives, which is exactly the "回退到内置版本"
 *    behaviour without a loading screen.
 * 5. render.
 */
import React from 'react'
import ReactDOM from 'react-dom/client'
import { unstable_HistoryRouter as HistoryRouter } from 'react-router-dom'
import App from './App'
import { TheaterProvider } from './theater'
import { initializeTheme } from '../sdk/theme'
import { createShell } from './modules/shell'
import './index.css'

initializeTheme()

// 服务器更新后，旧页面引用的分包已不存在：刷新一次拿到新版本。限制频率，避免一直刷新。
const RELOADED_AT = 'mediatree:shell:chunk_reloaded_at'
window.addEventListener('vite:preloadError', event => {
  try {
    if (Date.now() - Number(sessionStorage.getItem(RELOADED_AT)) < 60_000) return
    sessionStorage.setItem(RELOADED_AT, String(Date.now()))
  } catch {
    return
  }
  event.preventDefault()
  window.location.reload()
})

const shell = createShell()

// Not awaited on purpose (see 4). `refreshManifest` turns every failure into a
// status object, so there is nothing to catch here.
void shell.refreshManifest()

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    {/* One history for the shell *and* every feature root: two React trees cannot
        share a `BrowserRouter`, and §6.2's swap protocol needs both to react to the
        same navigation. */}
    <HistoryRouter history={shell.history as never}>
      <TheaterProvider>
        <App shell={shell} />
      </TheaterProvider>
    </HistoryRouter>
  </React.StrictMode>,
)
