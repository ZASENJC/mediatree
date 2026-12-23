export type ManualScraperName = 'auto' | 'tmdb_movie' | 'tmdb_tv' | 'tmdb_collection' | 'bangumi' | 'javdatabase' | (string & {})
export type ScrapeMediaType = 'movie' | 'tv' | 'collection' | (string & {})

export interface ScraperInfo {
  name: ManualScraperName
  label: string
  description: string
  supported_media_types: string[]
  requires_api_key: boolean
  enabled: boolean
  builtin: boolean
}

export interface ScraperPlugin {
  name: string
  version: string
  label: string
  description: string
  supported_media_types: string[]
  enabled: boolean
  builtin: boolean
  installed_at?: string
  updated_at?: string
  error?: string
  /** Sites an uploaded plugin may contact; absent for built-in ones and unknown lists. */
  net_hosts?: string[]
}

export interface ScrapeSearchResult {
  source: string
  source_id: string
  media_type: ScrapeMediaType
  title: string
  original_title?: string
  year?: string
  poster_url?: string
  overview?: string
  scraper?: ManualScraperName
}

export interface ScrapeSourceError {
  scraper: string
  detail: string
}

export interface ScrapeSearchResponse {
  results: ScrapeSearchResult[]
  /** 只在有来源出错时出现，旧后端没有。 */
  errors?: ScrapeSourceError[]
}

export interface LibrarySetting {
  media_root: string
  scraper: string
  tmdb_key: string
  password_hash?: string
  enabled: number
  /** 原来选的刮削器不能用了，`scraper` 是现在代替它的。 */
  scraper_fallback_from?: string
}

export interface MediaRoot {
  path: string
  label: string
  movie_count: number
  locked?: boolean
  scraper?: string
}

/** 系统自带的字体名以 `system/` 开头。 */
export interface SubtitleFont {
  name: string
  size: number
  family: string
}

export interface SubtitleTrack {
  index: number
  stream_index: number
  codec: string
  language: string
  title: string
  name?: string
  source?: string
  path?: string
  url?: string
  format?: string
  is_external?: boolean
  web_supported?: boolean
}

export interface ExternalAudioTrack {
  path: string
  name: string
  source?: string
  language?: string
  codec?: string
  format?: string
  title?: string
  is_external?: boolean
}

export interface FolderNode {
  name: string
  path: string
  is_leaf: boolean
  movie_count: number
  video_count?: number
  cover?: string
  random_cover?: string
  backdrop?: string
  display_title?: string
  children?: FolderNode[]
  media_root?: string
  created_max?: string
  release_date_max?: string
  watched_count?: number
  folder_watched?: boolean
  progress_percent?: number
  tmdb_id?: number
  tmdb_type?: string
  special_count?: number
  show_specials?: boolean
}

/**
 * A `cast` / `crew` element as the **detail** endpoint parses it.
 *
 * DIFF-061: the shape differs per endpoint and must not be normalised:
 * - `/api/detail/{id}` → parsed array of these objects;
 * - every list endpoint (`/api/movies`, `/api/favorites`, `/api/search`,
 *   `/api/recent-watched`, `/api/review-queue`) → the raw JSON **string** the
 *   Python backend reads straight out of the TEXT column;
 * - `/api/folder/specials` → `[]`.
 *
 * See `StaffEntry` for the union the SDK uses on list items.
 */
export interface StaffMember {
  name: string
  character?: string
  role?: string
  job?: string
  department?: string
  /** Same optionality the existing `Detail.tsx` consumers already assume. */
  profile_path?: string
  person_id?: string
  source?: string
}

/**
 * DIFF-061: the two wire forms of the same column.
 *
 * - list endpoints → `string` (raw JSON text);
 * - `/api/detail/{id}` → `StaffMember[]`;
 * - `/api/folder/specials` → `[]`.
 *
 * The union exists for code that has to accept either without knowing which
 * endpoint it is looking at (for example a shared card component). Converting
 * between them is an explicit call to `staffList()` — the SDK never decodes at
 * the transport layer.
 */
export type StaffEntry = string | StaffMember[] | null | undefined

/**
 * One row of a **list** endpoint — `/api/movies`, `/api/favorites`,
 * `/api/search`, `/api/recent-watched`, `/api/review-queue`.
 *
 * DIFF-061: on these routes `cast` / `crew` are the raw JSON **strings** the
 * Python backend reads straight out of the TEXT column
 * (`'[{"name": "基努·里维斯", ...}]'`). That is frozen behaviour: the backend
 * must not start decoding them, or every list response drifts from the A6
 * corpus. `/api/folder/specials` is the exception inside the list family — it
 * overwrites both fields with `[]` — hence the union. Anything that needs an
 * array calls `staffList()` explicitly; nothing is decoded at the transport
 * layer.
 */
export interface MovieListItem extends Omit<Movie, 'cast' | 'crew'> {
  /** Raw JSON string (list routes) or `[]` (`/api/folder/specials`). */
  cast?: StaffEntry
  crew?: StaffEntry
}

/**
 * `/api/detail/{id}`: the same columns, already parsed by the backend
 * (DIFF-061). This is the only endpoint where they are arrays.
 */
export interface MovieDetail extends Omit<MovieListItem, 'cast' | 'crew'> {
  cast?: StaffMember[]
  crew?: StaffMember[]
}

export interface Movie {
  id: number
  path: string
  code: string
  title?: string
  original_title?: string
  overview?: string
  actress?: string
  director?: string
  series?: string
  studio?: string
  genre?: string
  dvd_id?: string
  release_date?: string
  duration?: number
  cover_local?: string
  cover_remote?: string
  fanart_local?: string
  javdb_url?: string
  keywords?: string
  studios?: string
  tagline?: string
  status?: string
  content_rating?: string
  scraper_source?: string
  source_id?: string
  javdb_id?: string
  javdb_score?: number
  javdb_likes?: number
  javdb_thumbnails?: string[]
  javdb_comments?: string[]
  folder_levels?: string
  tags?: string[]
  media_root?: string
  created_at?: string
  updated_at?: string
  tmdb_id?: number
  tmdb_type?: string
  tmdb_season?: number
  tmdb_episode?: number
  episode_title?: string
  episode_overview?: string
  episode_still?: string
  episode_still_local?: string
  clean_title?: string
  episode_number?: number
  episode_label?: string
  display_title?: string
  external_audio_tracks?: ExternalAudioTrack[]
  /**
   * DIFF-061: `Movie` describes the **detail** shape, where `/api/detail/{id}`
   * has already parsed these columns into arrays. List endpoints return the raw
   * JSON string instead — use `MovieListItem` there, and never call `.map()` on
   * a list row without going through `staffList()`.
   */
  cast?: StaffMember[]
  crew?: StaffMember[]
  playback_position?: number
  progress_percent?: number
  content_role?: 'main' | 'special' | string
  special_parent_levels?: string
}

export interface FolderSpecialsResponse {
  show_specials: boolean
  special_count: number
  movies: Movie[]
}

export interface Category {
  id: number
  name: string
  movie_ids: number[]
  created_at?: string
}

export interface Config {
  tmdb_access_token: string
  tmdb_configured: boolean
  media_root: string
  update_check_enabled: boolean
  update_check_interval_hours: number
}

export interface UpdateInfo {
  version: string
  runtime_version?: string
  current_source?: 'base' | 'app-package' | 'docker-image'
  base_version?: string
  effective_version?: string
  overlay_active?: boolean
  overlay_is_outdated?: boolean
  status_note?: string
}

export interface VersionEntry {
  version: string
  display_version: string
  name?: string
  published_at: string
  html_url: string
  body?: string
  source: 'github-release' | string
  update_type?: 'app-package' | 'docker-image-required'
  size?: number
  requires_image_update?: boolean
  required_image_version?: string
  reason?: string
}

export interface DockerHubLatestBaseline {
  version?: string
  display_version?: string
  published_at?: string
  html_url?: string
  source?: 'dockerhub-latest' | string
  status?: 'ok' | 'unknown' | string
  reason?: string
}

export interface LatestSyncWarning {
  type: 'dockerhub-latest-outdated' | string
  severity: 'warning' | string
  release_version: string
  release_display_version?: string
  release_published_at?: string
  dockerhub_latest_version?: string
  dockerhub_latest_updated_at?: string
  evidence?: 'version' | 'timestamp' | string
  message: string
  action: string
}

export interface UpdateCheckResult {
  current_version: string
  runtime_version?: string
  current_source?: 'base' | 'app-package' | 'docker-image'
  base_version?: string
  effective_version?: string
  overlay_active?: boolean
  overlay_is_outdated?: boolean
  status_note?: string
  has_update: boolean
  dockerhub_latest?: DockerHubLatestBaseline | null
  latest_sync_warning?: LatestSyncWarning | null
  versions: VersionEntry[]
  /** 读不到版本列表的原因，旧后端没有。 */
  error?: string
}

export interface UpdateStatus {
  status: 'idle' | 'downloading' | 'verifying' | 'installing' | 'restarting' | 'success' | 'error'
  version: string
  downloaded: number
  total: number
  message: string
  update_type?: 'app-package' | 'docker-image' | ''
  logs?: string[]
  can_rollback?: boolean
  rollback_version?: string
  /** 上一个版本还在、但不能换回去的原因。 */
  rollback_note?: string
  updated_at?: number
}
