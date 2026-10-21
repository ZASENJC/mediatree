/**
 * import map installation (`04-hot-swap.md` §6.1 step 2, ADR-010).
 *
 * React, ReactDOM and react-router are **provided by the shell**; feature
 * bundles declare them as externals. Without an import map the browser resolves
 * `import 'react'` inside a remote chunk to a bare specifier and throws
 * `Failed to resolve module specifier "react"`. Worse, if a feature bundled its
 * own React, the feature's `createRoot` would run a second React copy and
 * `useState` would break across the boundary (two dispatchers).
 *
 * Timing is the subtle part: a module script's imports are resolved **before**
 * the script runs, so the map has to be in the document before the first
 * `import()`. The shell installs it at boot for the built-in bundle and extends
 * it after a manifest is accepted but *before* importing a remote entry. Chrome
 * accepts only one import map, so this module keeps exactly one and merges into
 * it.
 */

export interface ImportMapSpec {
  imports: Record<string, string>
}

/**
 * Specifiers the shell is responsible for (`03-contracts.md` §9.1). A manifest's
 * `import_map` is filtered to these: a feature may not smuggle in a different
 * `vue`, and more importantly a manifest may not paper over a missing React by
 * mapping it to something else.
 */
export const SHELL_PROVIDED_SPECIFIERS = [
  'react',
  'react/jsx-runtime',
  'react/jsx-dev-runtime',
  'react-dom',
  'react-dom/client',
  'react-router',
  'react-router-dom',
] as const

/** Internal marker so the shell never picks up someone else's map. */
const MARKER = 'data-mt-import-map'

let installed = false
const provided = new Map<string, string>()

export interface BuildImportMapOptions {
  /**
   * Where the shell's own copies live for the browser. Vite rewrites the shell's
   * `import React from 'react'` to a bundled chunk, so the shell cannot hand out
   * its own module URL; the map therefore points at the same immutable files the
   * build emits (`shell/modules/shellImportMap.ts`).
   */
  shellUrls: Record<string, string>
  /** Keys from the manifest's `import_map`; they win over the shell defaults. */
  remote?: Record<string, string>
}

export function buildImportMap(options: BuildImportMapOptions): ImportMapSpec {
  const imports: Record<string, string> = {}
  for (const specifier of SHELL_PROVIDED_SPECIFIERS) {
    const url = options.remote?.[specifier] ?? options.shellUrls[specifier]
    if (url) imports[specifier] = url
  }
  return { imports }
}

/**
 * `04 §6.1` step 2: apply the manifest's `import_map`. Called **before** the first
 * remote entry is imported, because an import map only affects module loads that
 * start after it exists.
 *
 * Only the shell-owned specifiers are taken over — a manifest that maps `react` to
 * the shell's own chunk is exactly the supported case, and anything outside the
 * list belongs to the feature bundle itself (which must be self-contained).
 */
export function installManifestImportMap(remote: Record<string, string>, doc?: Document): boolean {
  const imports: Record<string, string> = {}
  for (const specifier of SHELL_PROVIDED_SPECIFIERS) {
    if (remote[specifier]) imports[specifier] = remote[specifier]
  }
  if (!Object.keys(imports).length) return false
  return installImportMap({ imports }, { doc })
}

export interface InstallImportMapOptions {
  doc?: Document
}

/**
 * Installs (or extends) the single import map.
 *
 * Returns `true` when the DOM was touched. A specifier already mapped to a
 * **different** URL is an error: remapping `react` mid-session would give the
 * running feature roots a second React instance, which is exactly the failure
 * this module exists to prevent.
 */
export function installImportMap(spec: ImportMapSpec, options: InstallImportMapOptions = {}): boolean {
  const doc = options.doc ?? (typeof document !== 'undefined' ? document : undefined)
  if (!doc) return false

  const conflicts: string[] = []
  for (const [specifier, url] of Object.entries(spec.imports)) {
    const existing = provided.get(specifier)
    if (existing !== undefined && existing !== url) conflicts.push(`${specifier}: ${existing} → ${url}`)
  }
  if (conflicts.length) {
    throw new Error(`import map already provides different URLs: ${conflicts.join(', ')}`)
  }

  const fresh = Object.entries(spec.imports).filter(([specifier]) => !provided.has(specifier))
  if (!fresh.length) {
    // Nothing to add. Emitting `<script type="importmap">{"imports":{}}</script>`
    // would be harmless for the browser but misleading for anyone inspecting the
    // document, and Chrome allows only one map so a later real one could be refused.
    return false
  }

  const imports: Record<string, string> = Object.fromEntries(provided)
  for (const [specifier, url] of fresh) imports[specifier] = url

  let element = doc.querySelector<HTMLScriptElement>(`script[${MARKER}]`)
  if (!element) {
    element = doc.createElement('script')
    element.type = 'importmap'
    element.setAttribute(MARKER, '1')
    // Must be in the document before the first module script resolves imports.
    doc.head.appendChild(element)
  }
  element.textContent = JSON.stringify({ imports })

  for (const [specifier, url] of fresh) provided.set(specifier, url)
  installed = true
  return true
}

/** What the shell currently provides; used by the settings panel and by tests. */
export function providedImportMap(): Record<string, string> {
  return Object.fromEntries(provided)
}

/** `true` when the browser can resolve this bare specifier through the shell. */
export function providesSpecifier(specifier: string): boolean {
  return provided.has(specifier)
}

/** Test hook: forget the installed map (the DOM node is removed by the test). */
export function resetImportMap(): void {
  installed = false
  provided.clear()
}
