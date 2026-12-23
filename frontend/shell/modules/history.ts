/**
 * One history for the whole document.
 *
 * The shell renders its own `<Routes>` **and** every feature package mounts into
 * its own React root (`03-contracts.md` §9: "功能包在 mount 时自己创建 React
 * root"). Two independent React trees cannot share a `BrowserRouter`, because
 * `BrowserRouter` owns a history instance per tree: a `push` from a feature would
 * never re-render the shell. So the shell owns a single history object and hands
 * it to both trees through `unstable_HistoryRouter`.
 *
 * This file deliberately implements the ~80 lines of history we need instead of
 * depending on the `history` package (not a declared dependency) or on
 * `@remix-run/router` (a transitive dependency of `react-router-dom`, i.e. not
 * ours to import).
 */

export type HistoryAction = 'POP' | 'PUSH' | 'REPLACE'

export interface ShellLocation {
  pathname: string
  search: string
  hash: string
  state: unknown
  key: string
}

type To = string | { pathname?: string; search?: string; hash?: string }

export interface ShellHistory {
  readonly action: HistoryAction
  readonly location: ShellLocation
  createHref(to: To): string
  encodeLocation(to: To): { pathname: string; search: string; hash: string }
  push(to: To, state?: unknown): void
  replace(to: To, state?: unknown): void
  go(delta: number): void
  listen(cb: (update: { action: HistoryAction; location: ShellLocation }) => void): () => void
}

let keySeq = 0

function nextKey(): string {
  keySeq += 1
  return `mt-${Date.now().toString(36)}-${keySeq.toString(36)}`
}

/** `'/a/b?x=1#h'` → `{pathname:'/a/b', search:'?x=1', hash:'#h'}`. */
export function parseHref(href: string): { pathname: string; search: string; hash: string } {
  const url = new URL(href, 'http://mediatree.local')
  return { pathname: url.pathname, search: url.search, hash: url.hash }
}

function normalizeTo(to: To): { pathname: string; search: string; hash: string } {
  if (typeof to === 'string') return parseHref(to)
  return {
    pathname: to.pathname || '/',
    search: to.search || '',
    hash: to.hash || '',
  }
}

export interface CreateHistoryOptions {
  window?: Window
}

/**
 * Browser history the shell and every feature root subscribe to.
 *
 * Only `pushState` / `replaceState` / `popstate` are used, which is what makes it
 * work in jsdom (tests) and in the Capacitor WebView (no `history` polyfill).
 */
export function createShellHistory(options: CreateHistoryOptions = {}): ShellHistory {
  const win = options.window ?? (typeof window !== 'undefined' ? window : undefined)
  if (!win) throw new Error('createShellHistory needs a window')

  let action: HistoryAction = 'POP'
  let location: ShellLocation = {
    ...parseHref(win.location.pathname + win.location.search + win.location.hash),
    state: win.history.state ?? null,
    key: nextKey(),
  }
  const listeners = new Set<(update: { action: HistoryAction; location: ShellLocation }) => void>()

  const emit = () => {
    const update = { action, location }
    listeners.forEach(listener => listener(update))
  }

  const apply = (nextAction: HistoryAction, to: To, state: unknown) => {
    const { pathname, search, hash } = normalizeTo(to)
    const href = `${pathname}${search}${hash}`
    if (nextAction === 'PUSH') win.history.pushState(state ?? null, '', href)
    else win.history.replaceState(state ?? null, '', href)
    action = nextAction
    location = { pathname, search, hash, state: state ?? null, key: nextKey() }
    emit()
  }

  const onPopState = () => {
    const href = `${win.location.pathname}${win.location.search}${win.location.hash}`
    action = 'POP'
    location = { ...parseHref(href), state: win.history.state ?? null, key: nextKey() }
    emit()
  }

  win.addEventListener('popstate', onPopState)

  return {
    get action() {
      return action
    },
    get location() {
      return location
    },
    createHref(to) {
      const { pathname, search, hash } = normalizeTo(to)
      return `${pathname}${search}${hash}`
    },
    encodeLocation(to) {
      return normalizeTo(to)
    },
    push(to, state) {
      apply('PUSH', to, state)
    },
    replace(to, state) {
      apply('REPLACE', to, state)
    },
    go(delta) {
      win.history.go(delta)
    },
    listen(cb) {
      listeners.add(cb)
      return () => {
        listeners.delete(cb)
      }
    },
  }
}

/**
 * A view of the shell history in which the current location can be *masked*.
 *
 * Why: the settings drawer opens as a background route (`App.tsx` keeps the
 * previous page visible under `/settings`, `CCR-001`). The shell's `<Routes
 * location={mainRouteLocation}>` handles that for the shell tree; feature roots
 * need the same view or the page underneath the drawer would react to
 * `/settings` and reset its own state.
 */
export function createMaskedHistory(
  history: ShellHistory,
  mask: () => { pathname: string; search: string } | null,
): ShellHistory & { refresh(): void } {
  const listeners = new Set<Parameters<ShellHistory['listen']>[0]>()
  const translate = (loc: ShellLocation): ShellLocation => {
    const masked = mask()
    if (!masked) return loc
    return { ...loc, pathname: masked.pathname, search: masked.search, hash: '' }
  }

  return {
    get action() {
      return history.action
    },
    get location() {
      return translate(history.location)
    },
    createHref: to => history.createHref(to),
    encodeLocation: to => history.encodeLocation(to),
    push: (to, state) => history.push(to, state),
    replace: (to, state) => history.replace(to, state),
    go: delta => history.go(delta),
    listen(cb) {
      listeners.add(cb)
      const stop = history.listen(update => cb({ action: update.action, location: translate(update.location) }))
      return () => {
        listeners.delete(cb)
        stop()
      }
    },
    /** 遮罩的内容变了，让页面重新读取当前位置。 */
    refresh() {
      const update = { action: history.action, location: translate(history.location) }
      listeners.forEach(listener => listener(update))
    },
  }
}
