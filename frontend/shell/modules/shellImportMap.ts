/**
 * Where the shell's own copies of React / ReactDOM / react-router live for the
 * browser (`ADR-010`, `04 §6.1` step 2).
 *
 * ADR-010 is unambiguous about *who* provides the libraries and who *hosts* the
 * files:
 *
 * - the shell owns the React / ReactDOM / react-router instances, so a feature
 *   package declares them as externals and must resolve to **the same** instances
 *   the shell is running (a second React copy means a second dispatcher, and
 *   `useState` inside the feature would break);
 * - the *URLs* come from the manifest — `04 §6.1` step 2 says "按清单中的 import
 *   map 和功能包入口地址加载", and `03-contracts.md` §9.1 shows the map pointing at
 *   `/modules/_shared/react-18.3.1.js`.
 *
 * So this module deliberately does **not** invent URLs. Inventing them would mean
 * shipping an import map that resolves `react` to a 404 — the worst possible
 * outcome, because the failure would surface as "feature chunk does not load"
 * rather than as "no map, use built-ins". The shell's own defaults are therefore
 * empty: with no manifest (the Python backend, ADR-001) the built-in bundle runs,
 * and it is statically imported, so it needs no map at all.
 *
 * Two opt-ins exist for deployments that pre-serve the shell's vendor chunks
 * themselves:
 * - `VITE_MT_SHELL_IMPORT_MAP` — a build-time JSON map;
 * - `window.__MT_SHELL_IMPORT_MAP__` — the same, injected at runtime.
 *
 * A manifest's `import_map` always wins for the specifiers it lists.
 */

import { buildImportMap, type ImportMapSpec } from './importMap'

interface EnvLike {
  BASE_URL?: string
  VITE_MT_SHELL_IMPORT_MAP?: string
}

/** `true` when the value looks like `{ "react": "/…" }`. */
function asSpecifierMap(value: unknown): Record<string, string> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const map: Record<string, string> = {}
  for (const [specifier, url] of Object.entries(value as Record<string, unknown>)) {
    if (typeof url === 'string' && url) map[specifier] = url
  }
  return Object.keys(map).length ? map : null
}

/**
 * The shell's own vendor URLs, from the two opt-in sources above.
 * Returns `{}` in the default build — see the module comment.
 */
export function shellImportMapUrls(env: EnvLike = importMetaEnv()): Record<string, string> {
  const injected = (globalThis as { __MT_SHELL_IMPORT_MAP__?: unknown }).__MT_SHELL_IMPORT_MAP__
  const fromRuntime = asSpecifierMap(injected)
  if (fromRuntime) return fromRuntime

  if (env.VITE_MT_SHELL_IMPORT_MAP) {
    try {
      const parsed = asSpecifierMap(JSON.parse(env.VITE_MT_SHELL_IMPORT_MAP))
      if (parsed) return parsed
    } catch (error) {
      // A malformed build-time map is a packaging bug: fail loud rather than
      // silently shipping features that cannot resolve React.
      console.error('[shell] VITE_MT_SHELL_IMPORT_MAP is not valid JSON', error)
    }
  }
  return {}
}

/**
 * The map the shell installs at boot, before any feature is mounted.
 *
 * Empty by default. The manifest's map is layered on top through
 * {@link installManifestImportMap} once a manifest is accepted.
 */
export function shellImportMap(env: EnvLike = importMetaEnv()): ImportMapSpec {
  return buildImportMap({ shellUrls: shellImportMapUrls(env) })
}

function importMetaEnv(): EnvLike {
  try {
    return (import.meta as unknown as { env?: EnvLike }).env ?? {}
  } catch {
    return {}
  }
}
