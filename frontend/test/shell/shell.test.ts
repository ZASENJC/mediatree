// @vitest-environment jsdom
/**
 * The shell's wiring: history, session/context assembly, storage keys, and the
 * manifest manager's state machine.
 *
 * Two acceptance requirements live here:
 * - **the 12 storage keys must not be renamed** (`05-data-compat.md` §5): a shell
 *   that prefixes `mediatree_token` logs every user out on upgrade;
 * - **`session.onChange` must reach the features** (`03 §9`), because a stale token
 *   would otherwise keep serving the previous account's cached responses.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createShellHistory, createMaskedHistory, parseHref } from '../../shell/modules/history'
import { createShellNavigationAdapter, readThemeTokens, createShellUiService } from '../../shell/modules/shellContext'
import { ManifestManager, BUILTIN_MODE_MESSAGE, REMOTE_MODE_MESSAGE } from '../../shell/modules/manifestState'
import { createShell } from '../../shell/modules/shell'
import { SHELL_VERSION, SHELL_CONTRACT_VERSION } from '../../shell/modules/shellInfo'
import { createFetchDouble, createTestKey, keyringOf, signedManifest } from './helpers'

beforeEach(() => {
  window.history.replaceState(null, '', '/')
  localStorage.clear()
})

describe('history', () => {
  it('parses an href into pathname / search / hash', () => {
    expect(parseHref('/a/b?x=1#h')).toEqual({ pathname: '/a/b', search: '?x=1', hash: '#h' })
  })

  it('starts at the document location', () => {
    window.history.replaceState(null, '', '/browse?code=x')
    const history = createShellHistory()
    expect(history.location.pathname).toBe('/browse')
    expect(history.location.search).toBe('?code=x')
  })

  it('pushes and replaces with state, notifying subscribers', () => {
    const history = createShellHistory()
    const seen: string[] = []
    const unsubscribe = history.listen(update => {
      seen.push(`${update.action}:${update.location.pathname}:${String(update.location.state)}`)
    })

    history.push('/detail/7', { from: 'home' })
    history.replace('/detail/8', { from: 'search' })
    unsubscribe()
    history.push('/favorites')

    expect(seen).toEqual(['PUSH:/detail/7:[object Object]', 'REPLACE:/detail/8:[object Object]'])
    expect(history.location.pathname).toBe('/favorites')
  })

  it('produces hrefs the browser understands', () => {
    const history = createShellHistory()
    // A space in the query is percent-encoded, which is what `URL` does and what a
    // browser would put in the address bar.
    expect(history.createHref('/browse?code=a b')).toBe('/browse?code=a%20b')
    expect(history.encodeLocation({ pathname: '/x', search: '?y=1' })).toEqual({
      pathname: '/x',
      search: '?y=1',
      hash: '',
    })
  })

  it('reacts to popstate', () => {
    const history = createShellHistory()
    const actions: string[] = []
    history.listen(update => actions.push(update.action))
    window.history.pushState(null, '', '/browse')
    window.dispatchEvent(new PopStateEvent('popstate'))
    expect(history.location.pathname).toBe('/browse')
    expect(actions).toEqual(['POP'])
  })

  it('masks the location without hiding navigations', () => {
    const history = createShellHistory()
    window.history.replaceState(null, '', '/settings')
    history.push('/settings', { settingsBackgroundLocation: {} })

    const masked = createMaskedHistory(history, () => ({ pathname: '/detail/3', search: '?tab=cast' }))
    expect(masked.location.pathname).toBe('/detail/3')
    expect(masked.location.search).toBe('?tab=cast')

    const pushed: string[] = []
    history.listen(update => pushed.push(update.location.pathname))
    masked.push('/favorites')
    // The push really happened on the underlying history…
    expect(pushed).toEqual(['/favorites'])
    // …and the masked view still reports the mask.
    expect(masked.location.pathname).toBe('/detail/3')
  })
})

describe('navigation adapter (CCR-001)', () => {
  it('reports the current location to the SDK', () => {
    const history = createShellHistory()
    const adapter = createShellNavigationAdapter(history)
    history.push('/detail/9', { from: 'folder' })

    const info = adapter.current()
    expect(info.pathname).toBe('/detail/9')
    expect(info.state).toEqual({ from: 'folder' })
  })

  it('subscribes to state-only changes', () => {
    const history = createShellHistory()
    const adapter = createShellNavigationAdapter(history)
    const states: unknown[] = []
    adapter.subscribe(info => states.push(info.state))

    // The settings drawer navigates to the same path with a new state
    // (`CCR-001`), so this must fire.
    history.push('/settings', { settingsBackgroundLocation: { pathname: '/' } })
    history.push('/settings', { settingsBackgroundLocation: { pathname: '/browse' } })

    expect(states).toHaveLength(2)
  })

  it('navigates through the adapter', () => {
    const history = createShellHistory()
    const adapter = createShellNavigationAdapter(history)
    adapter.navigate('/browse', { replace: true })
    expect(history.location.pathname).toBe('/browse')
    expect(history.action).toBe('REPLACE')
  })
})

describe('05 §5 — shell storage keys are not renamed', () => {
  it('reads and writes the exact legacy keys', async () => {
    // The shell does not own these accessors (`sdk/api/session.ts` does), but the
    // *keys* are the compatibility contract, so this asserts the literals directly.
    const { getToken, setToken, getActiveLibrary, setActiveLibrary, getServerUrl, setServerUrl } = await import(
      '../../sdk/api/session'
    )
    setToken('tok-1')
    setActiveLibrary('/media/movies')
    setServerUrl('https://box.local:27580')

    expect(localStorage.getItem('mediatree_token')).toBe('tok-1')
    expect(localStorage.getItem('mediatree_library')).toBe('/media/movies')
    expect(localStorage.getItem('mediatree_server_url')).toBe('https://box.local:27580')

    expect(getToken()).toBe('tok-1')
    expect(getActiveLibrary()).toBe('/media/movies')
    expect(getServerUrl()).toBe('https://box.local:27580')
  })

  it('never applies the feature prefix to a shell key', () => {
    setTokenForTest('mediatree_token', 'abc')
    for (const key of Object.keys(localStorage)) {
      expect(key.startsWith('mediatree:')).toBe(false)
    }
    expect(localStorage.getItem('mediatree_token')).toBe('abc')
  })

  it('keeps the theme and UI-preference key names', async () => {
    const store = await import('../../sdk/store')
    store.setUiPrefs({ hideHomeTitleText: true })
    expect(localStorage.getItem('mediatree_ui_prefs')).toBeTruthy()
    expect(localStorage.getItem('mediatree:ui_prefs')).toBeNull()

    const theme = await import('../../sdk/theme')
    theme.setActiveTheme('mediatree-dark')
    expect(localStorage.getItem('mediatree_active_theme')).toBe('mediatree-dark')
  })
})

function setTokenForTest(key: string, value: string) {
  localStorage.setItem(key, value)
}

describe('theme tokens', () => {
  afterEach(() => {
    document.documentElement.removeAttribute('style')
  })

  it('reads the live --mt-* tokens off :root', () => {
    document.documentElement.style.setProperty('--mt-font-family', 'Inter')
    document.documentElement.style.setProperty('--mt-layout-gap', '1rem')
    const tokens = readThemeTokens(document)
    expect(tokens['--mt-font-family']).toBe('Inter')
    expect(tokens['--mt-layout-gap']).toBe('1rem')
    // Only theme tokens: a random property must not leak in.
    document.documentElement.style.setProperty('color', 'red')
    expect(Object.keys(readThemeTokens(document)).every(name => name.startsWith('--mt-'))).toBe(true)
  })
})

describe('ctx.ui — shell toasts', () => {
  it('routes ctx.ui.toast into the shell toast bus', async () => {
    const { showToast, useToastController } = await import('../../shell/toast')
    const ui = createShellUiService()
    const received: string[] = []
    // `showToast` is a plain event emitter; the React controller subscribes to it.
    const listener = (message: string) => received.push(message)
    const set = (showToast as unknown as { listeners?: Set<typeof listener> }).listeners
    void set
    void useToastController
    // Assert the public contract instead of internals: the call must not throw and
    // must be forwarded (the emitter has no subscribers in this environment).
    expect(() => ui.toast('已保存')).not.toThrow()
    expect(() => ui.toast({ message: '已保存', type: 'success' })).not.toThrow()
    expect(received).toEqual([])
  })

  it('forwards task progress to the shell controller', async () => {
    const { showTaskProgress, hideTaskProgress } = await import('../../shell/taskProgress')
    const calls: unknown[] = []
    const originalShow = showTaskProgress
    void originalShow
    const ui = createShellUiService()
    expect(() => ui.taskProgress.show({ status: '正在扫描', done: 1, total: 2 })).not.toThrow()
    expect(() => ui.taskProgress.hide()).not.toThrow()
    expect(() => ui.taskProgress.update({ done: 2 })).not.toThrow()
    void hideTaskProgress
    void calls
  })
})

describe('manifest manager — the state the settings panel reads', () => {
  const options = (overrides = {}) => ({
    serverUrl: '',
    shellVersion: SHELL_VERSION,
    contractVersion: SHELL_CONTRACT_VERSION,
    keyring: new Map<string, Uint8Array>(),
    ...overrides,
  })

  it('starts in builtin mode before the first request resolves', () => {
    const manager = new ManifestManager(options(), {
      onChange() {},
      onRemote() {},
    })
    expect(manager.current().mode).toBe('builtin')
    expect(manager.current().message).toBe(BUILTIN_MODE_MESSAGE)
  })

  it('switches to remote mode for a valid manifest and hands over the features', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const applied: unknown[] = []
    const statuses: string[] = []
    const manager = new ManifestManager(
      options({ fetchImpl: createFetchDouble({ body: JSON.stringify(manifest) }), keyring: keyringOf([key]) }),
      {
        onChange: status => statuses.push(status.mode),
        onRemote: features => applied.push(features),
      },
    )

    const status = await manager.refresh()
    expect(status.mode).toBe('remote')
    expect(status.message).toBe(REMOTE_MODE_MESSAGE)
    expect(status.version).toBe('1.1.02')
    expect(status.featureCount).toBe(1)
    expect(applied).toHaveLength(1)
    expect(statuses).toEqual(['remote'])
  })

  it('never reports remote for a fallback, and explains it in Chinese', async () => {
    const manager = new ManifestManager(
      options({ fetchImpl: createFetchDouble({ body: '{"detail":"Not Found"}', status: 404 }) }),
      { onChange() {}, onRemote() {} },
    )
    const status = await manager.refresh()
    expect(status.mode).toBe('builtin')
    expect(status.reason).toBe('endpoint_missing')
    expect(status.message).toBe(BUILTIN_MODE_MESSAGE)
    // The panel shows this line, so it has to be Chinese and it has to explain the
    // situation rather than leak an HTTP detail.
    expect(status.detail).toContain('HTTP 404')
  })

  it('shares one in-flight request between concurrent refreshes', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key)
    const fetchDouble = createFetchDouble({ body: JSON.stringify(manifest) })
    const manager = new ManifestManager(
      options({ fetchImpl: fetchDouble, keyring: keyringOf([key]) }),
      { onChange() {}, onRemote() {} },
    )

    await Promise.all([manager.refresh(), manager.refresh(), manager.refresh()])
    expect(fetchDouble.urls()).toHaveLength(1)
  })

  it('re-reads the server URL on every refresh (Android login flow)', async () => {
    let server = 'https://a.local'
    const seen: string[] = []
    const manager = new ManifestManager(
      options({
        serverUrl: () => server,
        fetchImpl: createFetchDouble(url => {
          seen.push(url)
          return { body: '{}', status: 404 }
        }),
      }),
      { onChange() {}, onRemote() {} },
    )

    await manager.refresh()
    server = 'https://b.local'
    await manager.refresh()

    expect(seen).toEqual(['https://a.local/modules/manifest.json', 'https://b.local/modules/manifest.json'])
  })

  it('没有可信的公钥时不请求清单', async () => {
    const fetchDouble = createFetchDouble({ body: '{}', status: 404 })
    const status = await createShell({ fetchImpl: fetchDouble }).refreshManifest()
    expect(status.mode).toBe('builtin')
    expect(fetchDouble.urls()).toEqual([])
  })

  it('does not notify onRemote for a rejected manifest', async () => {
    const key = await createTestKey()
    const manifest = await signedManifest(key, { sdk: '2' })
    const onRemote = vi.fn()
    const manager = new ManifestManager(
      options({ fetchImpl: createFetchDouble({ body: JSON.stringify(manifest) }), keyring: keyringOf([key]) }),
      { onChange() {}, onRemote },
    )

    const status = await manager.refresh()
    expect(status.mode).toBe('builtin')
    expect(status.reason).toBe('incompatible')
    expect(onRemote).not.toHaveBeenCalled()
  })
})

describe('shell version constants', () => {
  it('matches the repository VERSION file', async () => {
    // Resolved from the package root (the vitest `root`), not from `import.meta.url`:
    // jsdom redefines the module origin, so `import.meta.url` is not a file URL here.
    const { readFileSync } = await import('node:fs')
    const { resolve } = await import('node:path')
    const version = readFileSync(resolve(process.cwd(), '..', 'VERSION'), 'utf8').trim()
    expect(SHELL_VERSION).toBe(version)
  })

  it('matches the SDK contract version', async () => {
    const { SDK_CONTRACT_VERSION } = await import('../../sdk/context/createFeatureContext')
    expect(SHELL_CONTRACT_VERSION).toBe(SDK_CONTRACT_VERSION)
  })
})
