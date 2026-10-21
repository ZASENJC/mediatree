/**
 * Feature descriptors: the shell's uniform view of "which version of which
 * feature package do I have".
 *
 * Two sources, one shape (`04-hot-swap.md` §6.1):
 * - **builtin** — the bundle shipped inside `dist/modules/` (Web) or the APK
 *   (Android). It is the fallback the shell always trusts.
 * - **remote** — the entry the server's `/modules/manifest.json` points at, with
 *   an immutable hash in the URL (`…/1.2.00-3f9a1c/index.js`, `03 §7`).
 *
 * The swap logic does not care which one it holds; the difference is that a
 * remote entry is fetched, integrity-checked and evaluated, while a built-in
 * entry is a statically imported module.
 */

export interface FeatureDescriptor {
  id: string
  version: string
  kind: 'frontend-feature' | 'frontend-extension'
  source: 'builtin' | 'remote'
  /** Remote: an absolute or server-root-relative URL. Built-in: an opaque key. */
  entry: string
  css: string[]
  routes: string[]
  requires_api: string[]
  /** SRI hash of the remote entry chunk; verified before it is evaluated. */
  integrity?: string
}

/** What a loaded entry module has to look like (`03-contracts.md` §9). */
export interface RawFeatureModule {
  id?: string
  version?: string
  sdk?: string
  routes?: string[]
  mount?: (el: HTMLElement, ctx: unknown, props: unknown, snapshot?: unknown) => unknown
  update?: (props: unknown) => unknown
  snapshot?: () => unknown
  dispose?: () => unknown
  default?: unknown
}

/**
 * Loaders are injectable so tests never touch `import()` or `fetch`.
 * `signal` is what lets a cancelled load stop early: an aborted swap must not
 * keep evaluating chunks.
 */
export interface FeatureLoader {
  load(descriptor: FeatureDescriptor, signal?: AbortSignal): Promise<RawFeatureModule>
}

export type FeatureLoadStage = 'fetch' | 'integrity' | 'evaluate' | 'shape' | 'builtin'

export class FeatureLoadError extends Error {
  readonly featureId: string
  /** How far the load got before it failed. */
  readonly stage: FeatureLoadStage

  constructor(featureId: string, stage: FeatureLoadStage, message: string, cause?: unknown) {
    super(`[${featureId}] ${message}`)
    this.name = 'FeatureLoadError'
    this.featureId = featureId
    this.stage = stage
    if (cause !== undefined) (this as { cause?: unknown }).cause = cause
  }
}

/**
 * Normalises whatever a bundle exported into the `FeatureModule` shape.
 * A missing `mount`/`dispose` is a **shape** error, not a runtime error: the
 * shell has to know before it calls `dispose()` on the previous version.
 */
export function assertModuleShape(descriptor: FeatureDescriptor, raw: RawFeatureModule): RawFeatureModule {
  const module = pickModule(raw)
  if (!module) {
    throw new FeatureLoadError(descriptor.id, 'shape', 'entry does not export a feature module')
  }
  if (typeof module.mount !== 'function') {
    throw new FeatureLoadError(descriptor.id, 'shape', 'module.mount is required')
  }
  if (typeof module.dispose !== 'function') {
    throw new FeatureLoadError(descriptor.id, 'shape', 'module.dispose is required')
  }
  if (module.id && module.id !== descriptor.id) {
    throw new FeatureLoadError(
      descriptor.id,
      'shape',
      `module.id "${module.id}" does not match the descriptor id`,
    )
  }
  if (module.sdk && module.sdk !== '1') {
    throw new FeatureLoadError(descriptor.id, 'shape', `module.sdk "${module.sdk}" is not SDK 1`)
  }
  return module
}

/** Accepts the `defineFeature()` export or an ESM `default` export. */
export function pickModule(raw: unknown): RawFeatureModule | null {
  if (!raw || typeof raw !== 'object') return null
  const candidate = raw as RawFeatureModule
  if (typeof candidate.mount === 'function') return candidate
  const fallback = candidate.default
  if (fallback && typeof fallback === 'object') {
    const nested = fallback as RawFeatureModule
    if (typeof nested.mount === 'function') return nested
  }
  return null
}

/** Appends the entry's stylesheets once per URL. */
export function ensureStyles(descriptor: FeatureDescriptor, doc: Document = document): void {
  for (const href of descriptor.css) {
    if (!href) continue
    const key = /[^a-zA-Z0-9]/g.test(href) ? href.replace(/[^a-zA-Z0-9]/g, '_').slice(-80) : href
    if (doc.querySelector(`link[data-mt-feature-css="${key}"]`)) continue
    const link = doc.createElement('link')
    link.rel = 'stylesheet'
    link.href = href
    link.dataset.mtFeatureCss = key
    link.dataset.mtFeatureId = descriptor.id
    doc.head.appendChild(link)
  }
}

/** Absolute URL for a descriptor entry, resolved against the API base or origin. */
export function resolveEntryUrl(entry: string, base: string): string {
  if (/^[a-z]+:/i.test(entry) || entry.startsWith('//')) return entry
  if (!base) return entry
  const trimmed = base.replace(/\/+$/, '')
  const path = entry.startsWith('/') ? entry : `/${entry}`
  return `${trimmed}${path}`
}
