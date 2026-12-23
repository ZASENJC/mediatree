import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { build } from 'esbuild'

// Resolve everything against the package root rather than the caller's cwd, so
// `npm run theme:test` behaves the same from the repo root or from frontend/.
// `test/sourcePaths.ts` keeps its paths relative to this directory.
const packageRoot = dirname(dirname(fileURLToPath(import.meta.url)))
process.chdir(packageRoot)

const outdir = await mkdtemp(join(tmpdir(), 'mediatree-theme-tests-'))
const outfile = join(outdir, 'theme.test.mjs')

try {
  await build({
    absWorkingDir: packageRoot,
    bundle: true,
    entryPoints: ['test/theme.test.ts'],
    format: 'esm',
    outfile,
    platform: 'node',
    sourcemap: 'inline',
  })

  await import(pathToFileURL(outfile).href)
  console.log('theme tests passed')
} finally {
  await rm(outdir, { recursive: true, force: true })
}
