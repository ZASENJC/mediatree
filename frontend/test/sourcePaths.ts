/**
 * Source-text assertions in the test suite read implementation files straight
 * off disk (`test/theme.test.ts`, `features/folder/folderTitle.test.ts`).
 *
 * Every one of those reads goes through this table so that a directory
 * restructuring only has to touch one file. Paths are resolved against the
 * process working directory, which `npm run` sets to the `frontend/` workspace
 * root — the same base `scripts/run-theme-tests.mjs` uses for its esbuild
 * `absWorkingDir`.
 *
 * See docs/rust-refactor/specs/frontend-inventory.md §6.4 (B11 measured that
 * moving a single `index.css` broke 19 of 50 tests).
 */
export const SRC = {
  indexCss: 'shell/index.css',
  app: 'shell/App.tsx',
  mediaGridMotion: 'shell/useMediaGridMotion.ts',
  settings: 'features/settings/Settings.tsx',
  home: 'features/home/Home.tsx',
  sortDropdown: 'components/SortDropdown.tsx',
  browse: 'features/browse/Browse.tsx',
  favorites: 'features/favorites/Favorites.tsx',
  folderPage: 'features/folder/FolderPage.tsx',
  folderTitle: 'features/folder/folderTitle.tsx',
  movieCard: 'features/folder/MovieCard.tsx',
  movieCardCover: 'features/folder/movieCardCover.ts',
  videoPlayer: 'features/player/VideoPlayer.tsx',
  detail: 'features/detail/Detail.tsx',
  setupWizard: 'features/setup/SetupWizard.tsx',
} as const

export type SourcePathKey = keyof typeof SRC
