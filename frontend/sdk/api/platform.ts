import { request } from './client'

/** 旧后端没有这些接口：401 / 404 只说明功能不存在，不代表登录过期。 */
const probe = { keepSession: true } as const

const post = (body?: unknown) => ({
  method: 'POST',
  ...(body === undefined
    ? {}
    : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }),
})

const query = (params: Record<string, string | number | undefined>): string => {
  const search = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== '') search.set(key, String(value))
  }
  const text = search.toString()
  return text ? `?${text}` : ''
}

export type TaskState =
  | 'queued'
  | 'running'
  | 'cancelling'
  | 'cancelled'
  | 'done'
  | 'failed'
  | 'interrupted'

export interface Task {
  id: string
  kind: string
  /** 扫描与刮削任务是媒体库路径。 */
  scope?: string | null
  owner?: string
  trigger?: string | null
  state: TaskState
  cancel_requested?: boolean
  progress?: { done?: number; total?: number; success?: number; failed?: number; skipped?: number } | null
  result?: Record<string, unknown> | null
  error?: unknown
  created_at: string | number
  updated_at?: string | number
  finished_at?: string | number | null
}

export interface ServiceModule {
  id: string
  kind: string
  version: string
  state: string
  healthy: boolean
  needs_operator?: boolean
  last_error?: string | null
}

export interface BackupSchedule {
  enabled: boolean
  interval_hours: number
  keep: number
  last_run: string | number | null
  last_error: string | null
  next_run: string | number | null
}

export interface BackupFile {
  name: string
  size: number
  created_at: string | number
}

export interface RestoreResult {
  ok: boolean
  /** 找不到对应影片的标签、观看记录和分类数；旧后端不统计。 */
  orphan_count?: number
  /** 要给用户看的说明，例如损坏的原数据库留在哪里；旧后端没有。 */
  notice?: string
}

export interface HealthItem {
  id: number
  title: string
  code?: string
  /** 相对媒体库根目录的路径。 */
  path: string
  size?: number | null
}

export interface LibraryHealth {
  media_root: string
  /** 每类问题的真实总数；列表本身可以截断。 */
  counts: {
    duplicates: number
    missing_episodes: number
    unscraped: number
    missing_cover: number
    pending_review: number
  }
  duplicates?: { key: string; title: string; movies: HealthItem[] }[]
  missing_episodes?: { folder: string; title: string; season: number | null; present: number[]; missing: number[] }[]
  unscraped?: HealthItem[]
  missing_cover?: HealthItem[]
  pending_review?: HealthItem[]
}

export const platformApi = {
  tasks: (limit = 50, signal?: AbortSignal) =>
    request<{ tasks: Task[] }>(`/tasks${query({ limit })}`, { ...probe, signal }).then(data => data.tasks),

  cancelTask: (id: string) => request<Task>(`/tasks/${encodeURIComponent(id)}/cancel`, post()),

  modules: () => request<{ modules: ServiceModule[] }>('/modules', probe).then(data => data.modules),

  controlModule: (id: string, action: 'enable' | 'disable' | 'restart') =>
    request<{ ok: boolean }>(`/modules/${encodeURIComponent(id)}/${action}`, post()),

  downloadToken: (path: string) =>
    request<{ token: string; expires_at: number }>('/download-token', { ...post({ method: 'GET', path }), ...probe, keepCache: true }),

  backupSchedule: () => request<BackupSchedule>('/backup/schedule', probe),

  saveBackupSchedule: (data: Pick<BackupSchedule, 'enabled' | 'interval_hours' | 'keep'>) =>
    request<BackupSchedule>('/backup/schedule', post(data)),

  backups: () => request<{ backups: BackupFile[]; note?: string }>('/backups', probe),

  startBackup: () => request<Task>('/backups', post()),

  deleteBackup: (name: string) =>
    request<{ ok: boolean }>(`/backups/${encodeURIComponent(name)}`, { method: 'DELETE' }),

  restoreBackup: (name: string) =>
    request<RestoreResult>(`/backups/${encodeURIComponent(name)}/restore`, post()),

  /** `summary` 只要计数，用来决定入口是否显示。 */
  libraryHealth: (mediaRoot: string, summary = false, signal?: AbortSignal) =>
    request<LibraryHealth>(`/library/health${query({ media_root: mediaRoot, summary: summary ? 1 : undefined })}`, {
      ...probe,
      signal,
    }),
}
