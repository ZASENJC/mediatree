import { moduleInfo } from '../moduleInfo'

/** 接口错误。`message` 可以直接显示给用户。 */
export class ApiError extends Error {
  readonly status: number
  readonly code: string
  readonly module: string
  /** 429 / 503 的 `Retry-After`，单位秒；没有时为 0。 */
  readonly retryAfter: number

  constructor(message: string, init: { status: number; code?: string; module?: string; retryAfter?: number }) {
    super(message)
    this.name = 'ApiError'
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
      return '数据存储服务正在恢复，暂时无法保存，请稍后再试'
    case 'plugin_unavailable':
      return `刮削插件${body.plugin ? `“${text(body.plugin)}”` : ''}暂时不可用，请稍后再试或换一个来源`
    default:
      return ''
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
  const message =
    unavailableMessage(body) ||
    detailMessage(body.detail) ||
    text(body.error) ||
    (isHtml || raw.startsWith('{') ? '' : raw) ||
    (res.status === 401 ? 'Unauthorized' : res.statusText) ||
    `HTTP ${res.status}`
  return new ApiError(message, {
    status: res.status,
    code: text(body.code),
    module: text(body.module),
    retryAfter: parseRetryAfter(res.headers.get('Retry-After')),
  })
}

const UNAVAILABLE_CODES = new Set(['module_unavailable', 'storage_unavailable', 'plugin_unavailable'])

/** 服务暂时不可用（会自己恢复），区别于请求本身有问题。 */
export function isUnavailable(error: unknown): error is ApiError {
  return error instanceof ApiError && error.status === 503 && UNAVAILABLE_CODES.has(error.code)
}

export function isAbortError(error: unknown): boolean {
  return (error as { name?: string } | null)?.name === 'AbortError'
}

/** 旧后端没有这个接口：对应入口应当隐藏。 */
export function isUnsupported(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 404 || error.status === 405 || error.status === 401)
}

/** 给用户看的错误文字；网络断开时浏览器的英文报错换成中文。 */
export function errorText(error: unknown, fallback = '操作失败，请稍后再试'): string {
  if (error instanceof ApiError) return error.message || fallback
  if (error instanceof TypeError) return '无法连接服务器，请检查网络后重试'
  return (error instanceof Error && error.message) || fallback
}
