import { authHeaders } from './client'
import { apiErrorFrom, ApiError, isUnsupported } from './errors'
import { platformApi } from './platform'
import { getApiBase, isNativeApp } from './session'

function clickLink(href: string, filename?: string) {
  const link = document.createElement('a')
  link.href = href
  if (filename) link.download = filename
  link.style.display = 'none'
  document.body.appendChild(link)
  link.click()
  link.remove()
}

function filenameFrom(res: Response): string {
  const match = /filename="?([^";]+)"?/i.exec(res.headers.get('Content-Disposition') || '')
  return match?.[1] ?? 'mediatree_backup'
}

/**
 * 下载需要登录的文件。链接带不了 Authorization，所以先换一次性下载令牌；
 * 旧后端没有令牌接口，就带着登录信息取回来再另存。
 * App 里链接会交给系统浏览器下载，WebView 保存不了页面内生成的文件。
 */
export async function downloadFile(path: string): Promise<void> {
  try {
    const { token } = await platformApi.downloadToken(`/api${path}`)
    clickLink(`${getApiBase()}${path}${path.includes('?') ? '&' : '?'}dl=${encodeURIComponent(token)}`)
    return
  } catch (error) {
    if (!isUnsupported(error)) throw error
  }
  if (isNativeApp()) {
    throw new ApiError('当前服务器版本不支持在 App 内下载，请用浏览器打开 MediaTree 后下载', { status: 501 })
  }
  const res = await fetch(`${getApiBase()}${path}`, { headers: authHeaders(), cache: 'no-store' })
  if (!res.ok) throw await apiErrorFrom(res)
  const url = URL.createObjectURL(await res.blob())
  clickLink(url, filenameFrom(res))
  // 浏览器在点击后才开始读取，立刻回收会让大文件下载失败。
  window.setTimeout(() => URL.revokeObjectURL(url), 60_000)
}
