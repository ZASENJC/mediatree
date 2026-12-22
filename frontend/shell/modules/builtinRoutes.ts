/**
 * The route table the shell mounts, as **data**.
 *
 * Deliberately free of component imports so it can be asserted on without pulling
 * every page — and its dependencies (ArtPlayer, three.js, libass) — into a unit
 * test. `builtinBundle.ts` binds the ids to the actual components.
 *
 * `App.tsx` used to express this as a `<Routes>` tree; §6.2's swap protocol needs
 * it as data, since "which feature owns this route" is a lookup, not a render.
 */

export interface BuiltinRoute {
  id: string
  /** Route patterns the manifest advertises for this feature (`03 §9.1`). */
  routes: string[]
}

export const BUILTIN_ROUTES: BuiltinRoute[] = [
  { id: 'home', routes: ['/'] },
  { id: 'browse', routes: ['/browse'] },
  { id: 'folder', routes: ['/folder'] },
  { id: 'detail', routes: ['/detail/:id'] },
  { id: 'favorites', routes: ['/favorites'] },
  { id: 'settings', routes: ['/settings'] },
  { id: 'health', routes: ['/library-health'] },
  { id: 'login', routes: ['/login'] },
  { id: 'setup', routes: ['/setup'] },
  // No routes: these three have no page of their own. `player` is rendered *by*
  // `detail` today, and the two extensions are loaded by the player. They are
  // registered as feature packages anyway, because `04 §6.2` names them as the
  // things the playback lock pins — the lock can only pin a package the catalogue
  // knows about. F6 replaces these placeholders with the real player and extension
  // bundles; the shell's side of the contract does not change.
  { id: 'player', routes: [] },
  { id: 'extension-ass', routes: [] },
  { id: 'extension-vr', routes: [] },
]

/**
 * Features the shell mounts *outside* the router's route table: the settings
 * drawer renders on top of the current page, and the player is a component of the
 * detail page until F6 gives it a route.
 */
export const DRAWER_FEATURE_IDS = ['settings'] as const
export const PLAYBACK_PAGE_FEATURE_IDS = ['player', 'extension-ass', 'extension-vr'] as const

/** Route → feature id, for the shell's own `match()` fallback. */
export function builtinRouteIds(): string[] {
  return BUILTIN_ROUTES.map(route => route.id)
}
