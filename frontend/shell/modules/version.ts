/**
 * Version comparison for the frontend module manifest
 * (`docs/rust-refactor/04-hot-swap.md` §6.1 and `03-contracts.md` §9.1).
 *
 * The shell compares two of its own versions against values that come from a
 * remote manifest (`shell_min`, `sdk`). Both sides are dotted decimal strings
 * such as `1.1.01`, so this deliberately does **not** implement a general
 * semver: no ranges, no pre-release tags, no build metadata. It answers the
 * only two questions the shell has to answer, and a malformed version never
 * silently "passes" — it fails loud so the shell falls back to the built-in
 * bundle instead of loading something it cannot judge.
 */

export interface ParsedVersion {
  major: number
  minor: number
  patch: number
}

/** Parses `1.2.03` / `1.2` / `1`. Returns `null` for anything else. */
export function parseVersion(input: string): ParsedVersion | null {
  if (typeof input !== 'string') return null
  const trimmed = input.trim()
  if (!/^\d+(\.\d+){0,2}$/.test(trimmed)) return null
  const [major, minor = '0', patch = '0'] = trimmed.split('.')
  const parsed = { major: Number(major), minor: Number(minor), patch: Number(patch) }
  if (!Object.values(parsed).every(n => Number.isSafeInteger(n) && n >= 0)) return null
  return parsed
}

/**
 * Negative when `a < b`, zero when equal, positive when `a > b`.
 * Throws for unparsable input: a version check that cannot be evaluated is a
 * configuration error, and `04 §6.1` says that ends in a fallback, not in a
 * guess.
 */
export function compareVersions(a: string, b: string): number {
  const left = parseVersion(a)
  const right = parseVersion(b)
  if (!left) throw new Error(`invalid version: ${JSON.stringify(a)}`)
  if (!right) throw new Error(`invalid version: ${JSON.stringify(b)}`)
  return (
    left.major - right.major ||
    left.minor - right.minor ||
    left.patch - right.patch
  )
}

/** `true` when `actual` satisfies the `minimum` the manifest demands. */
export function satisfiesMinimum(actual: string, minimum: string): boolean {
  return compareVersions(actual, minimum) >= 0
}
