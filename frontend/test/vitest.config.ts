/**
 * Vitest configuration for the frontend test suites.
 *
 * The one thing this file has to do, discovered the hard way:
 *
 * **Resolve React's development build.** React 18.3 is published as
 * `if (process.env.NODE_ENV === 'production') require('./cjs/react.production.min.js')`,
 * so the choice is a *runtime* check of `process.env.NODE_ENV`, not a package
 * `exports` condition. Vitest sets `NODE_ENV=test`, which falls into the
 * production branch, whose `act()` throws
 * "act(...) is not supported in production builds of React". Defining
 * `process.env.NODE_ENV` as `development` for the test bundle fixes it for React
 * and react-dom together.
 *
 * `environment` stays `node` on purpose: the SDK suite (`test/sdk`) injects its own
 * storage and `fetch` and needs no DOM, and each DOM test opts in with a
 * `// @vitest-environment jsdom` pragma.
 *
 * The file sits under `test/` and `root` points back at the package root, because
 * `frontend/` is a shared directory (`06-collaboration.md` §3 red line 1) and only
 * `frontend/package.json`'s `scripts` entry may point here.
 */
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vitest/config'

export default defineConfig({
  root: fileURLToPath(new URL('..', import.meta.url)),
  define: {
    'process.env.NODE_ENV': JSON.stringify('development'),
  },
  resolve: {
    // `development` last so any condition-based package also picks its dev build.
    conditions: ['module', 'browser', 'development'],
  },
  test: {
    environment: 'node',
    // jsdom gives no `localStorage` on an opaque origin, so every DOM test that
    // touches the shell's storage keys would throw. A real origin fixes it.
    environmentOptions: {
      jsdom: { url: 'http://localhost/' },
    },
    include: [
      'test/sdk/**/*.test.ts',
      'test/shell/**/*.test.{ts,tsx}',
      'test/features/**/*.test.{ts,tsx}',
    ],
    // React 18's `act()` needs `IS_REACT_ACT_ENVIRONMENT`, and jsdom needs a
    // `matchMedia` stub; both are inert for the node-environment SDK suite.
    setupFiles: ['test/shell/setup.ts'],
    // `test/theme.test.ts` is a `node:test` suite driven by
    // `scripts/run-theme-tests.mjs` (`npm run theme:test`); collecting it here
    // would run it twice and without its esbuild step.
    exclude: ['test/theme.test.ts', '**/node_modules/**'],
  },
})
