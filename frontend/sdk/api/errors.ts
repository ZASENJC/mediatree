import { setDatabaseDamaged } from '../databaseDamage'
import { moduleInfo } from '../moduleInfo'

/** 接口错误。给用户看的文字用 `errorText()` 取，不要直接用 `message`。 */
export class ApiError extends Error {
  /** `message` 说明了原因；为 false 时它只是 `HTTP 500` 之类，应换成页面自己的说法。 */
  readonly explained: boolean
  readonly status: number
  readonly code: string
  readonly module: string
  /** 429 / 503 的 `Retry-After`，单位秒；没有时为 0。 */
  readonly retryAfter: number

  constructor(message: string, init: { status: number; code?: string; module?: string; retryAfter?: number }) {
    super(message || `HTTP ${init.status}`)
    this.name = 'ApiError'
    this.explained = Boolean(message)
    this.status = init.status
    this.code = init.code ?? ''
    this.module = init.module ?? ''
    this.retryAfter = init.retryAfter ?? 0
  }
}

type ErrorBody = { detail?: unknown; error?: unknown; code?: unknown; module?: unknown; plugin?: unknown }

const text = (value: unknown): string => (typeof value === 'string' ? value : '')

function unavailableMessage(body: ErrorBody): string {
  switch (body.code) {
    case 'module_unavailable':
      return `“${moduleInfo(text(body.module)).label || '相关'}”服务暂时不可用，请稍后再试`
    case 'storage_unavailable':
      return '数据存储服务正在启动或恢复数据，请稍后再试'
    case 'plugin_unavailable':
      return `刮削插件${body.plugin ? `“${text(body.plugin)}”` : ''}暂时不可用，请稍后再试或换一个来源`
    default:
      return ''
  }
}

/** 框架按状态码自动填的文字，不算原因。 */
const GENERIC = new Set([
  'bad request', 'not found', 'method not allowed', 'too many requests', 'internal server error',
  'bad gateway', 'service unavailable', 'gateway timeout',
])

/** 后端沿用的英文提示。 */
const TRANSLATED: Record<string, string> = {
  'Invalid credentials': '账号或密码错误',
  'username required': '请输入账号',
  'password must be at least 8 characters': '密码至少需要 8 位',
  'Authentication is already initialized': '管理员账号已经创建，请刷新页面后登录',
  'Authentication is not initialized': '还没有创建管理员账号，请刷新页面',
  'media_root not found': '找不到这个媒体库，可能没有挂载或已停用',
  'media_root disabled': '这个媒体库已停用',
  'Library password required': '此媒体库已加密，请先输入密码',
  'Movie not found': '找不到这部影片，可能已被删除',
  'No movies found in folder': '这个文件夹里没有影片',
  'No fields to update': '没有需要保存的修改',
  'All scrapers failed': '所有来源都没有找到匹配的信息，可以试试手动刮削',
  'TMDB not configured': '还没有配置 TMDB 令牌，请先在设置中填写',
  'Special content does not support scraping': '花絮不支持刮削',
  'Javdatabase is only available for libraries using the javdatabase scraper': '只有刮削来源选了 Javdatabase 的媒体库才能使用它',
  'Plugin is used by a library': '有媒体库正在使用这个插件，请先换成别的来源',
  'Plugin name is reserved': '插件名称与内置插件重复',
  'Only .zip scraper plugins are supported': '只支持 .zip 格式的刮削插件',
  'Only font files allowed (.ttf, .otf, .ttc, .woff, .woff2)': '只支持 .ttf、.otf、.ttc、.woff、.woff2 格式的字体',
  'Invalid backup file': '备份文件无效或已损坏',
  'Invalid file type, expected .db or .tar.gz': '只能使用 .db 或 .tar.gz 格式的备份文件',
}

const reason = (value: string) => (GENERIC.has(value.trim().toLowerCase()) ? '' : TRANSLATED[value] ?? value)

/** 服务端没说原因时，这些状态码本身就能说明问题。 */
function statusMessage(status: number, retryAfter: number): string {
  switch (status) {
    case 401: return 'Unauthorized'
    case 413: return '文件太大，服务器拒绝接收'
    case 429: return `操作太频繁，请${retryAfter > 0 ? ` ${retryAfter} 秒后` : '稍后'}再试`
    case 503: return '服务正在启动或恢复数据，请稍后再试'
    case 502:
    case 504: return '服务器暂时没有响应，请稍后再试'
    default: return ''
  }
}

function detailMessage(detail: unknown): string {
  if (typeof detail === 'string') return detail
  // FastAPI 的 422 是数组，取第一条的说明。
  if (Array.isArray(detail)) return text((detail[0] as { msg?: unknown } | undefined)?.msg)
  return detail === undefined || detail === null ? '' : JSON.stringify(detail)
}

function parseRetryAfter(value: string | null): number {
  const seconds = Number(value)
  return value && Number.isFinite(seconds) && seconds > 0 ? Math.ceil(seconds) : 0
}

export async function apiErrorFrom(res: Response): Promise<ApiError> {
  const raw = await res.text().catch(() => '')
  let body: ErrorBody = {}
  try {
    const parsed: unknown = JSON.parse(raw)
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) body = parsed
  } catch {
    // 纯文本错误按原文显示。
  }
  const isHtml = /^\s*</.test(raw)
  const retryAfter = parseRetryAfter(res.headers.get('Retry-After'))
  const message =
    unavailableMessage(body) ||
    reason(detailMessage(body.detail) || text(body.error) || (isHtml || raw.startsWith('{') ? '' : raw)) ||
    statusMessage(res.status, retryAfter)
  // 所有请求的失败都经过这里，页面顶部据此提示去恢复。
  if (body.code === 'database_damaged') setDatabaseDamaged(true)
  return new ApiError(message, {
    status: res.status,
    code: text(body.code),
    module: text(body.module),
    retryAfter,
  })
}

/** 服务暂时不可用（会自己恢复），区别于请求本身有问题。 */
export function isUnavailable(error: unknown): error is ApiError {
  return error instanceof ApiError && error.status === 503 && error.code !== 'admin_lost'
}

/** 过一会儿自动重试就可能成功：断网、网关超时、服务暂停。 */
export function isTemporary(error: unknown): boolean {
  return !(error instanceof ApiError) || [502, 503, 504].includes(error.status)
}

export function isAbortError(error: unknown): boolean {
  return (error as { name?: string } | null)?.name === 'AbortError'
}

/** 旧后端没有这个接口：对应入口应当隐藏。 */
export function isUnsupported(error: unknown): boolean {
  if (!(error instanceof ApiError)) return false
  // 带原因的 404 是接口在、东西不在。
  return error.status === 401 || error.status === 405 || (error.status === 404 && !error.explained)
}

/** 给用户看的错误文字：服务端说了原因就用它，断网和常见状态码有固定说法，都没有时才用 `fallback`。 */
export function errorText(error: unknown, fallback = '操作失败，请稍后再试'): string {
  if (error instanceof ApiError) {
    if (error.message === 'Unauthorized') return '登录已过期，请重新登录'
    return error.explained ? error.message : fallback
  }
  if (error instanceof TypeError) return '无法连接服务器，请检查网络后重试'
  return (error instanceof Error && error.message) || fallback
}
