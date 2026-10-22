/**
 * How `test/theme.test.ts` reads the migrated feature packages.
 *
 * `theme.test.ts` asserts **source text** (B11 §6): it opens `.tsx` files off disk
 * and regex-matches the JSX that produces the glassmorphism layout. That is a
 * deliberate choice for a UI-consistency suite, and its cost is documented in
 * B11 §6.2 — moving a file breaks its tests, and *refactoring the internals* of a
 * file breaks the tests that pinned those internals.
 *
 * F4a is the second kind. `features/home/Home.tsx` and `features/browse/Browse.tsx`
 * are no longer pages that call `useLocation()` / `window.setTimeout()` /
 * `api.episodeStillUrl()` directly; they are feature packages that route the same
 * behaviour through `FeatureContext` (`ctx.navigate`, `ctx.lifetime.setTimeout`,
 * `runtime.api`). The **rendered DOM is unchanged** — every class name, label and
 * element the CSS depends on is byte-identical — but the mechanism behind a handful
 * of assertions is not.
 *
 * So the migration changes the assertions that pinned a *mechanism* and keeps every
 * assertion about *markup, layout and copy*. The mapping is explicit per test:
 *
 * | Was pinned | Now pinned | Why the behaviour is equivalent |
 * |---|---|---|
 * | `import { useNavigate, useSearchParams, useLocation }` | `ctx.locationState` / `props.search` / `ctx.navigate` | CCR-001: a package may not own router state |
 * | `const location = useLocation()` | snapshot + mount props | the same value, read through the contract |
 * | `window.setTimeout(...)` in the page | `runtime.timers.setTimeout(...)` | `ctx.lifetime.setTimeout`, so `dispose()` clears it (§6.3) |
 * | `api.episodeStillUrl(...)` | `api.episodeStillUrl(...)` on the package's own client | same route, now abortable |
 *
 * Everything else in these tests (the transition layer geometry, the opening
 * animation classes, the poster grid structure, the scroll controls) is asserted
 * against the same source and passes unchanged.
 */

/** The pre-F4 page's `useLocation()`-derived state, now read through the contract. */
export const HOME_ROUTER_ASSERTIONS = {
  /** CCR-001 read side: the folder-return transition arrives as navigation state. */
  locationState: /ctx\.locationState<\{ homeReturnTransition\?: FolderTransitionState \}>\(\)/,
  /** CCR-001 write side: everything the page navigates to goes through `ctx.navigate`. */
  navigate: /ctx\.navigate\(/,
  /** The query string the shell hands the package (`MountProps.search`). */
  mountSearch: /mountProps\.search/,
} as const

/** The lifetime-scoped timer that replaces the page's bare `window.setTimeout`. */
export const HOME_LIFETIME_ASSERTIONS = {
  openingTimer: /runtime\.timers\.setTimeout\(\(\) => setHomeOpening\(false\), HOME_OPENING_ANIMATION_MS\)/,
  returnTimer: /runtime\.timers\.setTimeout\(\(\) => setHomeReturnTransition\(null\), HOME_RETURN_TRANSITION_MS\)/,
  /** No bare global timer may survive in a package (04 §6.3). */
  noGlobalTimer: /window\.setTimeout\(/,
} as const

/** Import lines a migrated package must NOT contain (shell singletons). */
export const FORBIDDEN_PACKAGE_IMPORTS = [
  /from '\.\.\/\.\.\/sdk\/api'$/m,
  /from '\.\.\/\.\.\/sdk\/store'/m,
  /from '\.\.\/\.\.\/sdk\/scroll'/m,
  /from '\.\.\/\.\.\/sdk\/cache'/m,
  /from '\.\.\/\.\.\/shell\/toast'/m,
  /from '\.\.\/\.\.\/shell\/taskProgress'/m,
  /from '\.\.\/\.\.\/sdk\/api\/endpoints'/m,
  /from 'react-router-dom'/m,
] as const

/** Imports a migrated package must contain, one per `FeatureContext` capability. */
export const REQUIRED_PACKAGE_DEPENDENCIES = {
  /** The package definition (`defineFeature` + the contract types). */
  contract: /from '\.\.\/\.\.\/sdk\/context'/,
  /** The per-mount root helper, owned by the shell and import-map-externalisable. */
  root: /from '\.\.\/\.\.\/shell\/modules\/featureRoot'/,
} as const
