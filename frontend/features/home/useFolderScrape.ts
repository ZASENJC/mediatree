import { useRef, useState } from 'react'
import { errorText, isAbortError } from '../../sdk/api/errors'
import type { ManualScraperName, ScrapeSearchResponse, ScrapeSearchResult } from '../../sdk/api/types'
import type { FolderActionProps } from './folderActions'
import type { SearchBackdrop } from './homeApi'

const NOTHING: ScrapeSearchResponse = { results: [] }

/** 手动刮削整个文件夹。状态留在首页：重新加载列表时窗口会暂时卸载。 */
export function useFolderScrape({ runtime, folder, load }: FolderActionProps) {
  const { ctx, api } = runtime
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [source, setSource] = useState<ManualScraperName>('auto')
  const [found, setFound] = useState(NOTHING)
  const [backdrops, setBackdrops] = useState<SearchBackdrop[]>([])
  const [searching, setSearching] = useState(false)
  const [applying, setApplying] = useState(false)
  /** 被取代的旧搜索结束时，不能关掉新搜索的“搜索中”。 */
  const latest = useRef(0)

  const show = () => {
    setQuery(folder.name || '')
    setSource('auto')
    setFound(NOTHING)
    setOpen(true)
  }

  const close = () => {
    setOpen(false)
    setFound(NOTHING)
  }

  const changeQuery = (value: string) => {
    setQuery(value)
    setFound(NOTHING)
  }

  const search = async () => {
    const keyword = query.trim()
    if (!keyword) return
    const run = (latest.current += 1)
    try {
      const cfg = await api.getConfig()
      if (!cfg.tmdb_configured && (source === 'auto' || source.startsWith('tmdb'))) {
        ctx.ui.toast('TMDB 读访问令牌未配置，刮削可能失败，请在设置中填写令牌')
      }
    } catch {}
    setSearching(true)
    try {
      const { results = [], errors } = await runtime.searchScrape(keyword, source, folder.mediaRoot)
      setFound({ results, errors })
      if (results.length > 0) {
        api.fetchSearchBackdrops(results).then(data => setBackdrops(data.backdrops || [])).catch(() => {})
      } else if (!errors?.length) {
        ctx.ui.toast('没有找到匹配结果')
      }
    } catch (error) {
      if (!isAbortError(error)) {
        console.error('Search scrape failed', error)
        ctx.ui.toast(`搜索失败：${errorText(error, '请查看后端日志')}`)
      }
    } finally {
      if (latest.current === run) setSearching(false)
    }
  }

  const apply = async (result: ScrapeSearchResult) => {
    if (applying) return
    setApplying(true)
    ctx.ui.taskProgress.show({ status: '正在刮削媒体信息...' })
    try {
      runtime.clearCache()
      const res = await api.applyFolderScrape(folder.path, folder.mediaRoot, result.source_id, result.source, result.media_type)
      if (res.ok) {
        ctx.ui.toast(`已应用: ${res.title}`)
        close()
        setQuery('')
        ctx.ui.taskProgress.show({ status: '刮削完成', done: 1, total: 1 })
        runtime.timers.setTimeout(() => ctx.ui.taskProgress.hide(), 3500)
        await load()
      } else {
        ctx.ui.taskProgress.hide()
        ctx.ui.toast('应用失败')
      }
    } catch (error) {
      ctx.ui.taskProgress.hide()
      ctx.ui.toast(`替换失败：${errorText(error, '请查看后端日志')}`)
    } finally {
      setApplying(false)
    }
  }

  const applyBackdrop = (url: string) => {
    api
      .changeFolderBackdrop(folder.path, folder.mediaRoot, url)
      .then(() => {
        ctx.ui.toast('背景图已更新')
        void load()
      })
      .catch(error => ctx.ui.toast(errorText(error, '背景图更新失败')))
  }

  const backdropOf = (result: ScrapeSearchResult) =>
    backdrops.find(
      item =>
        item.source_id === result.source_id &&
        item.source === result.source &&
        (item.media_type || '') === (result.media_type || ''),
    )?.backdrop_url

  return { open, query, source, found, searching, applying, show, close, changeQuery, setSource, search, apply, applyBackdrop, backdropOf }
}

export type FolderScrape = ReturnType<typeof useFolderScrape>
