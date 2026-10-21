/**
 * The shell version the feature manifest is checked against.
 *
 * `04-hot-swap.md` §6.1 compares `manifest.shell_min` with the running shell, and
 * `03-contracts.md` §9 exposes it as `ctx.host.shellVersion`. It has to be a
 * literal in the bundle: `vite.config.ts` is owned by another lane, so the shell
 * cannot take a `define`. `test/shell/version.test.ts` asserts this constant
 * equals the repository `VERSION` file, which makes the duplication enforceable
 * instead of a comment.
 */
export const SHELL_VERSION = '1.1.01'

/** Contract version this shell's SDK implements (`SDK_CONTRACT_VERSION`). */
export const SHELL_CONTRACT_VERSION = '1.0.0'
