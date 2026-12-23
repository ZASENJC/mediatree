/**
 * The shell's feature catalogue: which feature packages exist, which version is
 * active, and which route each one owns.
 *
 * Sources of truth, in order:
 * 1. the server manifest, when it loaded and verified (`04 §6.1` step 2);
 * 2. the built-in bundle otherwise — and *always* as the fallback for any id the
 *    remote manifest does not list, so a partial manifest cannot blank out a page
 *    the shell still ships.
 *
 * The catalogue is also where the **playback lock** is enforced on the version
 * level: a pinned id keeps its current descriptor until the lock is released, no
 * matter how often the manifest changes.
 */

import type { FeatureDescriptor } from './descriptor'
import { PlaybackLock } from './runtime'

export interface RouteMatcher {
  regex: RegExp
  names: string[]
  /** Number of captured params, used for route precedence. */
  score: number
  pattern: string
}

export interface RouteMatch {
  pattern: string
  featureId: string
  params: Record<string, string>
}

const ESCAPE_RE = /[.*+?^${}()|[\]\\]/g

/** Compiles `/detail/:id` into a matcher. A trailing slash is insignificant. */
export function compilePattern(pattern: string): RouteMatcher {
  const normalized = pattern.length > 1 ? pattern.replace(/\/+$/, '') : pattern
  const names: string[] = []
  let source = ''
  for (const segment of normalized.split('/')) {
    if (!segment) continue
    if (segment.startsWith(':')) {
      names.push(segment.slice(1))
      source += '/([^/]+)'
      continue
    }
    // `*` is the login/setup catch-all the shell needs before a token exists.
    if (segment === '*') {
      source += '(?:/.*)?'
      continue
    }
    source += `/${segment.replace(ESCAPE_RE, '\\$&')}`
  }
  if (!source) source = '/'
  return { regex: new RegExp(`^${source}/?$`), names, score: names.length, pattern }
}

export function matchPattern(
  pathname: string,
  matcher: RouteMatcher,
): Record<string, string> | null {
  const target = pathname.length > 1 ? pathname.replace(/\/+$/, '') : pathname
  const match = matcher.regex.exec(target || '/')
  if (!match) return null
  const params: Record<string, string> = {}
  matcher.names.forEach((name, index) => {
    params[name] = decodeURIComponent(match[index + 1] ?? '')
  })
  return params
}

export interface FeatureCatalogOptions {
  /** Built-in descriptors: the bundle that ships with the shell. */
  builtin: FeatureDescriptor[]
  playbackLock?: PlaybackLock
  /** `true` when the remote manifest is the active source. */
  usingRemote?: boolean
}

export class FeatureCatalog {
  private readonly builtinOrder: string[]
  private readonly descriptors = new Map<string, FeatureDescriptor>()
  private readonly pinned = new Map<string, FeatureDescriptor>()
  private routes: Array<{ featureId: string; matcher: RouteMatcher }> = []
  private readonly playbackLock: PlaybackLock
  private remoteActive: boolean
  private manifestVersion: string | null = null

  constructor(options: FeatureCatalogOptions) {
    this.playbackLock = options.playbackLock ?? new PlaybackLock()
    this.builtinOrder = options.builtin.map(descriptor => descriptor.id)
    for (const descriptor of options.builtin) this.descriptors.set(descriptor.id, descriptor)
    this.remoteActive = options.usingRemote ?? false
    this.rebuildRoutes()
  }

  /** Feature ids in built-in order, so mounting order stays stable. */
  ids(): string[] {
    const ids = [...this.builtinOrder]
    for (const id of this.descriptors.keys()) if (!ids.includes(id)) ids.push(id)
    return ids
  }

  get(id: string): FeatureDescriptor | null {
    return this.descriptors.get(id) ?? null
  }

  all(): FeatureDescriptor[] {
    return this.ids()
      .map(id => this.descriptors.get(id))
      .filter((descriptor): descriptor is FeatureDescriptor => Boolean(descriptor))
  }

  isRemoteActive(): boolean {
    return this.remoteActive
  }

  getManifestVersion(): string | null {
    return this.manifestVersion
  }

  // ── remote manifest ───────────────────────────────────────────────────────

  /**
   * Applies a verified manifest. Features the manifest does not list keep their
   * built-in descriptor, so a manifest shipping one changed package cannot blank
   * out the rest of the app.
   */
  applyRemote(descriptors: FeatureDescriptor[], manifestVersion: string | null): void {
    this.remoteActive = true
    this.manifestVersion = manifestVersion
    for (const descriptor of descriptors) {
      // A pinned (playback-locked) feature keeps its mounted version.
      if (this.pinned.has(descriptor.id)) continue
      this.descriptors.set(descriptor.id, descriptor)
    }
    this.rebuildRoutes()
  }

  /**
   * Marks a feature as remote-failed so the next mount uses the built-in bundle.
   * Used when the remote entry 404s or fails its integrity check (§6.1 says a
   * manifest problem falls back; a single broken entry must not break the page).
   */
  fallBackToBuiltin(id: string, builtin: FeatureDescriptor | null): FeatureDescriptor | null {
    if (!builtin) return null
    this.descriptors.set(id, builtin)
    this.rebuildRoutes()
    return builtin
  }

  // ── playback lock (§6.2) ──────────────────────────────────────────────────

  /** Pins the given ids to their currently catalogued descriptor. */
  pin(ids: readonly string[]): void {
    for (const id of ids) {
      const descriptor = this.descriptors.get(id)
      if (descriptor) this.pinned.set(id, descriptor)
    }
  }

  unpin(ids?: readonly string[]): void {
    for (const id of ids ?? [...this.pinned.keys()]) this.pinned.delete(id)
  }

  isPinned(id: string): boolean {
    return this.pinned.has(id)
  }

  /**
   * The version to switch to, or `null` when nothing should change. Returns `null`
   * while the playback lock holds this id, which is how "播放中不切换播放器功能包"
   * is enforced at the catalogue level as well as in the runtime.
   */
  nextVersion(id: string, candidate: FeatureDescriptor): FeatureDescriptor | null {
    if (this.playbackLock.locks(id) || this.pinned.has(id)) return null
    const current = this.descriptors.get(id)
    if (current && current.version === candidate.version && current.entry === candidate.entry) {
      return null
    }
    return candidate
  }

  /** Commits a candidate that is about to be swapped in. */
  activate(descriptor: FeatureDescriptor): void {
    this.descriptors.set(descriptor.id, descriptor)
    this.rebuildRoutes()
  }

  // ── routing ───────────────────────────────────────────────────────────────

  match(pathname: string): RouteMatch | null {
    let best: RouteMatch | null = null
    let bestScore = -1
    for (const binding of this.routes) {
      const params = matchPattern(pathname, binding.matcher)
      if (!params) continue
      // More literal segments and more params both raise the score; a longer
      // pattern wins ties so `/detail/:id` beats a hypothetical `/`.
      const score = binding.matcher.pattern.length * 10 + binding.matcher.score
      if (score > bestScore) {
        bestScore = score
        best = { pattern: binding.matcher.pattern, featureId: binding.featureId, params }
      }
    }
    return best
  }

  routePatterns(): string[] {
    return this.routes.map(binding => binding.matcher.pattern)
  }

  private rebuildRoutes(): void {
    const bindings: Array<{ featureId: string; matcher: RouteMatcher }> = []
    for (const descriptor of this.all()) {
      for (const pattern of descriptor.routes) {
        bindings.push({ featureId: descriptor.id, matcher: compilePattern(pattern) })
      }
    }
    this.routes = bindings
  }
}
