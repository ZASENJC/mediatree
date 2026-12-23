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
  movieCard: 'components/MovieCard.tsx',
  movieCardCover: 'components/movieCardCover.ts',
  videoPlayer: 'features/player/VideoPlayer.tsx',
  detail: 'features/detail/Detail.tsx',
  setupWizard: 'features/setup/SetupWizard.tsx',
} as const

/** 设置页拆成多个文件，对它的文本断言针对整个功能目录，而不是某一个文件。 */
export const SETTINGS_SOURCES = [
  SRC.settings,
  'features/settings/settingsUi.tsx',
  'features/settings/ThemePanel.tsx',
  'features/settings/AccountPanel.tsx',
  'features/settings/BackupPanel.tsx',
  'features/settings/AutoBackupPanel.tsx',
  'features/settings/UpdatePanel.tsx',
  'features/settings/ChangelogModal.tsx',
  'features/settings/ServicesPanel.tsx',
  'features/settings/FontsPanel.tsx',
] as const

/** 首页同样拆成多个文件，按页面上从上到下的顺序排列，先后顺序的断言才有意义。 */
export const HOME_SOURCES = [
  'features/home/ContinueStrip.tsx',
  SRC.home,
  'features/home/FolderGrid.tsx',
  'features/home/homeCards.ts',
  'features/home/useFolderActions.tsx',
  'features/home/useFolderCover.tsx',
  'features/home/useFolderScrape.ts',
  'features/home/FolderScrapeModal.tsx',
] as const

export type SourcePathKey = keyof typeof SRC
