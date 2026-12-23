/**
 * `@mediatree/sdk` contract types — `docs/rust-refactor/03-contracts.md` §9
 * plus the two approved contract change requests:
 *
 * - CCR-001: `locationState()` / `onNavigate()` (navigation state, read + subscribe)
 * - CCR-002: `ScopedStorage` with the `raw` (shell keys, no prefix) and
 *   `session` (sessionStorage, `scroll_*` family) partitions
 *
 * The type definitions in this file belong to the contract owner
 * (`06-collaboration.md` §3 red line 1). Implementers change them only by CCR.
 */

/** Every subscription in the SDK returns one of these. */
export type Unsubscribe = () => void

// ─── storage (CCR-002) ──────────────────────────────────────────────────────

/**
 * Shell-level localStorage keys. **Not one of these may be renamed** — see
 * `05-data-compat.md` §5. Adding the `mediatree:<featureId>:` prefix to any of
 * them logs every user out, loses custom themes and resets every resume
 * position, so they are reachable only through `ctx.storage.raw`.
 *
 * The two `${number}` families are prefix-matched at runtime (`mediatree_pos_`
 * + digits / `mediatree_vr_` + digits), because a literal union cannot express
 * "one key per movie id".
 */
export type ShellStorageKey =
  | 'mediatree_token'
  | 'mediatree_library'
  | 'mediatree_server_url'
  | 'mediatree_media_token'
  | 'mediatree_active_theme'
  | 'mediatree_custom_themes'
  | 'mediatree_excluded'
  | 'mediatree_ui_prefs'
  | 'mediatree_vol'
  | `mediatree_pos_${number}`
  | `mediatree_vr_${number}`

/**
 * CCR-002: the private scope (`get/set/remove`) and the shell scope (`raw`)
 * coexist. They may not be mixed: feature data goes through the prefixed
 * accessors, shell keys go through `raw`, and `raw` throws for anything that is
 * not on the whitelist.
 */
export interface ScopedStorage {
  /** Feature-private: the key gets the `mediatree:<featureId>:` prefix. */
  get(key: string): string | null
  set(key: string, value: string): void
  remove(key: string): void
  /** Shell-level existing keys: **no prefix**, whitelist only. */
  raw: {
    get(key: ShellStorageKey): string | null
    set(key: ShellStorageKey, value: string): void
    remove(key: ShellStorageKey): void
  }
  /** sessionStorage, used by the `scroll_*` family. No prefix, no whitelist. */
  session: {
    get(key: string): string | null
    set(key: string, value: string): void
    remove(key: string): void
  }
}

// ─── lifetime ───────────────────────────────────────────────────────────────

/**
 * Per-feature lifetime. Everything a feature creates (timers, listeners,
 * requests) must go through this object so that `dispose()` returns the counts
 * required by `04-hot-swap.md` §6.3 to the pre-mount values.
 *
 * `dispose()`, `clearTimeout()`, `clearInterval()` and `stats()` are additions
 * on top of `03-contracts.md` §9: the shell needs a teardown entry point, and
 * F6 needs the counters for the unload check. No contract member is removed.
 */
export interface FeatureLifetime {
  /** Human-readable owner, used in dispose error logs. */
  readonly label: string
  readonly signal: AbortSignal
  setTimeout: typeof setTimeout
  setInterval: typeof setInterval
  clearTimeout(id: ReturnType<typeof setTimeout>): void
  clearInterval(id: ReturnType<typeof setInterval>): void
  /**
   * Contract signature. The permissive overload next to it exists because
   * `EventTarget` is not always `window`: features listen on media elements and
   * custom `EventTarget`s too, and those event names are not in
   * `WindowEventMap`. The narrow signature is unchanged, so the contract text
   * still holds verbatim.
   */
  addEventListener<K extends keyof WindowEventMap>(
    target: EventTarget,
    type: K,
    cb: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ): void
  addEventListener(
    target: EventTarget,
    type: string,
    cb: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ): void
  onDispose(fn: () => void | Promise<void>): void
  /** Runs every disposer (LIFO), clears timers and listeners, then aborts `signal`. */
  dispose(): Promise<void>
  readonly disposed: boolean
  /** Live counts, for the unload check in `04-hot-swap.md` §6.3. */
  stats(): LifetimeStats
}

export interface LifetimeStats {
  timeouts: number
  intervals: number
  listeners: number
  disposers: number
  disposed: boolean
}

// ─── session / api ──────────────────────────────────────────────────────────

/**
 * Suite: the scope the API cache is keyed on. All five values are read at
 * request time, never captured once, so switching server / account / library
 * cannot serve another scope's data (K-05).
 */
export interface ApiScope {
  serverUrl: string
  tokenFingerprint: string
  activeLibrary: string
  featureId: string
  contractVersion: string
}

export interface SessionService {
  token(): string
  activeLibrary(): string
  serverUrl(): string
  /** Fires when the token, the server URL or the active library changes. */
  onChange(cb: () => void): Unsubscribe
}

export interface ApiRequestOptions {
  method?: string
  headers?: Record<string, string>
  /** JSON body (objects are serialised) or a `BodyInit` (FormData / Blob / string). */
  body?: unknown
  /** Extra cancellation, combined with `ctx.lifetime.signal`. */
  signal?: AbortSignal
  /** Default: `true` for GET/HEAD, `false` for everything else. */
  cache?: boolean
  ttlMs?: number
  /**
   * 不是 GET 但没有改媒体库的内容（搜索、换令牌），不清缓存。其余的写请求结束后，
   * 所有功能包和共用页面的缓存都会失效，调用处不用再 `clear()`。
   */
  keepCache?: boolean
  /** Tags this response can later be invalidated by. */
  tags?: string[]
  /** Skip the `Authorization` header (login / setup / public endpoints). */
  skipAuth?: boolean
}

/**
 * Scoped API client. Generic parameters are filled with the generated DTOs from
 * `sdk/src/generated` (C2) — this file intentionally does not redeclare them.
 */
export interface ApiClient {
  readonly scope: ApiScope
  request<T>(url: string, options?: ApiRequestOptions): Promise<T>
  get<T>(url: string, options?: ApiRequestOptions): Promise<T>
  post<T>(url: string, body?: unknown, options?: ApiRequestOptions): Promise<T>
  put<T>(url: string, body?: unknown, options?: ApiRequestOptions): Promise<T>
  delete<T>(url: string, body?: unknown, options?: ApiRequestOptions): Promise<T>
  /** Uncached, unmerged `fetch` with the same auth + lifetime wiring. */
  fetchRaw(url: string, options?: ApiRequestOptions): Promise<Response>
  /** The exact cache key `03-contracts.md` §9 specifies. */
  cacheKey(url: string, options?: ApiRequestOptions): string
  /** Drop cached entries carrying any of the tags. */
  invalidate(tags: string | string[]): void
  /** Drop everything, in every feature and in `sdk/cache.ts` (also called on `session.onChange`). */
  clear(): void
  /** Live statistics, used by tests and by the shell's diagnostics. */
  stats(): { cached: number; inflight: number }
}

// ─── media ──────────────────────────────────────────────────────────────────

export interface MediaService {
  /** Prefix a media API path with the API base and append the media token. */
  resolve(url: string): string
  /** Single-flight token acquisition; `force` ignores the cached token. */
  ensureToken(force?: boolean): Promise<string>
  /**
   * DIFF-003: `POST /api/download-token` then return `<apiBase><path>?dl=<token>`.
   * The token is bound to the method + path and expires after 60 seconds.
   */
  downloadUrl(path: string, options?: DownloadUrlOptions): Promise<string>
}

export interface DownloadUrlOptions {
  method?: string
  /** Override the API base (defaults to the session's server URL). */
  apiBase?: string
}

// ─── navigation (CCR-001) ───────────────────────────────────────────────────

export interface NavigationInfo {
  pathname: string
  search: string
  state: unknown
}

export interface NavigateOptions {
  replace?: boolean
  state?: unknown
}

/** What the shell hands to the SDK so a feature package can navigate. */
export interface NavigationAdapter {
  navigate(to: string, options?: NavigateOptions): void
  /** Current location; must be read lazily. */
  current(): NavigationInfo
  /** Subscribe to location changes, including `state`-only changes. */
  subscribe(cb: (info: NavigationInfo) => void): Unsubscribe
}

export interface NavigationService {
  navigate(to: string, options?: NavigateOptions): void
  /** CCR-001: read the state the last `navigate` wrote. */
  locationState<T = unknown>(): T | null
  /** CCR-001: subscribe to navigation, `state` changes included. */
  onNavigate(cb: (info: NavigationInfo) => void): Unsubscribe
}

// ─── events ─────────────────────────────────────────────────────────────────

export interface UiEvent<P = unknown> {
  type: string
  data?: P
  /**
   * Cache tags to invalidate when this event is delivered (03 §9). Example:
   * `['movies:<media_root>']`.
   */
  invalidate?: string[]
}

export interface EventBus {
  on<P = unknown>(type: string, cb: (event: UiEvent<P>) => void): Unsubscribe
  emit<P = unknown>(event: UiEvent<P>): void
}

// ─── ui / theme / host ──────────────────────────────────────────────────────

export type ToastInput =
  | string
  | { message: string; type?: 'info' | 'success' | 'error'; durationMs?: number }

export interface ModalSpec {
  title?: string
  /** Shell-specific payload; F3 defines the concrete variants. */
  [key: string]: unknown
}

export interface ModalHandle {
  close(): void
  /** Resolves when the modal is closed, however it was closed. */
  readonly closed: Promise<void>
}

export interface TaskProgressApi {
  show(state: Partial<TaskProgressState> & { visible?: boolean }): void
  hide(): void
  update(state: Partial<TaskProgressState>): void
}

export interface TaskProgressState {
  visible: boolean
  status: string
  done: number
  total: number
}

export interface UiService {
  toast(message: ToastInput): void
  confirm(message: string): Promise<boolean>
  openModal(spec: ModalSpec): ModalHandle
  taskProgress: TaskProgressApi
}

export type ThemeTokens = Record<string, string>

export interface ThemeService {
  tokens(): ThemeTokens
  onChange(cb: () => void): Unsubscribe
}

/** `GET /api/modules` states (`03-contracts.md` §7). */
export type ModuleState =
  | 'starting'
  | 'ready'
  | 'degraded'
  | 'draining'
  | 'stopped'
  | 'crashloop'
  | 'disabled'

export interface CapabilityState {
  module: string
  available: boolean
}

export interface Capabilities {
  shellVersion: string
  modules: Record<string, ModuleState>
  capabilities: Record<string, CapabilityState>
}

export interface HostService {
  shellVersion: string
  capabilities(): Promise<Capabilities>
  moduleStatus(id: string): ModuleState | 'unknown'
}

// ─── the context itself ─────────────────────────────────────────────────────

/**
 * `03-contracts.md` §9 `FeatureContext`, with CCR-001 (`locationState` /
 * `onNavigate`) and CCR-002 (`storage.raw` / `storage.session`) applied.
 */
export interface FeatureContext {
  api: ApiClient
  media: MediaService
  session: SessionService
  navigate(to: string, options?: NavigateOptions): void
  /** CCR-001: features may not call `useLocation()` directly. */
  locationState<T = unknown>(): T | null
  /** CCR-001: subscribe to navigation, `state` changes included. */
  onNavigate(cb: (info: NavigationInfo) => void): Unsubscribe
  events: EventBus
  ui: UiService
  theme: ThemeService
  storage: ScopedStorage
  lifetime: FeatureLifetime
  host: HostService
}

// ─── FeatureModule (§9) ─────────────────────────────────────────────────────

export interface MountProps {
  /** Route params of the matched route. */
  params: Record<string, string>
  /** Query string of the current location. */
  search: string
  /** Everything the shell considers props; features narrow it themselves. */
  [key: string]: unknown
}

export interface FeatureModule<S = unknown> {
  id: string
  version: string
  sdk: '1'
  /** e.g. `['/']` or `['/detail/:id']`. */
  routes: string[]
  mount(
    el: HTMLElement,
    ctx: FeatureContext,
    props: MountProps,
    snapshot?: S,
  ): void | Promise<void>
  update?(props: MountProps): void
  /** Called before a hot swap; the result is handed to the new `mount`. */
  snapshot?(): S
  dispose(): void | Promise<void>
}
