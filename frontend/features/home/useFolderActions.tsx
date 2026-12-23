import { useState, type MouseEvent } from 'react'
import { errorText } from '../../sdk/api/errors'
import type { FolderNode, Movie, ScraperInfo } from '../../sdk/api/types'
import { ROOT_FOLDER } from '../../sdk/folders'
import type { ActiveFolder, FolderActionProps } from './folderActions'
import { ApplyingNotice, FolderScrapeModal } from './FolderScrapeModal'
import HomeContextMenu, { type HomeContextMenuItem } from './HomeContextMenu'
import HomeEditModal, { type HomeEditFields } from './HomeEditModal'
import { useFolderCover } from './useFolderCover'
import { useFolderScrape } from './useFolderScrape'

const NO_FOLDER: ActiveFolder = { path: '', mediaRoot: '', name: '', specialCount: 0, showSpecials: false }

function scraperMayNeedTmdb(scraper?: string): boolean {
  const normalized = scraper === 'tmdb' ? 'tmdb_movie' : scraper || 'auto'
  return normalized === 'auto' || normalized.startsWith('tmdb')
}

/** 不需要窗口的操作：重新刮削、显示花絮、删除。 */
function useQuickActions({ runtime, folder, load }: FolderActionProps) {
  const { ctx, api } = runtime

  const rescan = async () => {
    runtime.clearCache()
    try {
      const [cfg, settings] = await Promise.all([api.getConfig(), api.librarySettings().catch(() => [])])
      const scraper = settings.find(item => item.media_root === folder.mediaRoot)?.scraper || 'auto'
      if (!cfg.tmdb_configured && scraperMayNeedTmdb(scraper)) {
        ctx.ui.toast('TMDB 读访问令牌未配置，刮削可能失败，请在设置中填写令牌')
      }
      await api.rescrapeFolder(folder.path, folder.mediaRoot)
      ctx.ui.toast('刮削任务已触发')
      void load()
    } catch (error) {
      ctx.ui.toast(`刮削失败：${errorText(error, '请查看后端日志')}`)
    }
  }

  const toggleSpecials = async () => {
    const next = !folder.showSpecials
    try {
      await api.setFolderSpecials(folder.path, folder.mediaRoot, next)
      ctx.ui.toast(next ? '已显示花絮' : '已隐藏花絮')
      await load()
    } catch (error) {
      ctx.ui.toast(errorText(error, '花絮显示设置失败'))
    }
  }

  const remove = async () => {
    const ok = await ctx.ui.confirm(`确定要删除目录 "${folder.name}" 下的所有影片？\n此操作不可撤销。`)
    if (!ok) return
    try {
      runtime.clearCache()
      await api.deleteFolder(folder.path, folder.mediaRoot)
      ctx.ui.toast('已删除')
      void load()
    } catch (error) {
      ctx.ui.toast(errorText(error, '删除失败'))
    }
  }

  return { rescan, toggleSpecials, remove }
}

function useFolderEdit({ runtime, folder, load }: FolderActionProps) {
  const { ctx, api } = runtime
  const [movie, setMovie] = useState<Movie | null>(null)

  const show = async () => {
    try {
      const { movies } = await api.movies({ folder: folder.path, media_root: folder.mediaRoot, limit: 1 })
      if (!movies || movies.length === 0) ctx.ui.toast('目录下无影片')
      else setMovie(movies[0])
    } catch (error) {
      ctx.ui.toast(errorText(error, '读取影片信息失败'))
    }
  }

  const save = async (fields: HomeEditFields) => {
    runtime.clearCache()
    try {
      await api.editFolder(folder.path, folder.mediaRoot, fields)
    } catch (error) {
      throw new Error(errorText(error, '保存失败'))
    }
  }

  const close = () => setMovie(null)
  const modal = movie && (
    <HomeEditModal
      movie={movie}
      onClose={close}
      onSaved={() => {
        close()
        void load()
      }}
      onSave={save}
    />
  )
  return { show, modal }
}

/** 文件夹的右键菜单，以及从菜单打开的窗口。 */
export function useFolderActions({ scrapers, libraryScrapers, refresh, ...shared }: Omit<FolderActionProps, 'folder'> & {
  scrapers: ScraperInfo[]
  /** 媒体库路径 → 刮削来源。 */
  libraryScrapers: Record<string, string>
  refresh: () => Promise<void>
}) {
  const [folder, setFolder] = useState(NO_FOLDER)
  const [position, setPosition] = useState<{ x: number; y: number } | null>(null)
  const props = { ...shared, folder }
  const quick = useQuickActions(props)
  const edit = useFolderEdit(props)
  const cover = useFolderCover({ ...props, refresh })
  const scrape = useFolderScrape(props)

  const openMenu = (e: MouseEvent, node: FolderNode) => {
    e.preventDefault()
    // 里面是互不相干的影片，菜单里的操作会把它们当成同一部作品。
    if (node.path === ROOT_FOLDER) return
    setFolder({
      path: node.path,
      mediaRoot: node.media_root || '',
      name: node.name,
      specialCount: node.special_count || 0,
      showSpecials: Boolean(node.show_specials),
    })
    setPosition({ x: e.clientX, y: e.clientY })
  }

  const items: HomeContextMenuItem[] = [
    { label: '重新刮削', onClick: quick.rescan },
    { label: '手动刮削', onClick: scrape.show },
    { label: '更换封面', onClick: cover.show },
    { label: '编辑信息', onClick: edit.show },
    ...(folder.specialCount > 0
      ? [{ label: `${folder.showSpecials ? '隐藏' : '显示'}花絮 (${folder.specialCount})`, onClick: quick.toggleSpecials }]
      : []),
    { label: '删除', danger: true, onClick: quick.remove },
  ]

  const overlays = (
    <>
      {position && <HomeContextMenu x={position.x} y={position.y} items={items} onClose={() => setPosition(null)} />}
      {scrape.open && (
        <FolderScrapeModal
          scrape={scrape}
          folderName={folder.name}
          scrapers={scrapers}
          allowJavdatabase={libraryScrapers[folder.mediaRoot] === 'javdatabase'}
        />
      )}
      {scrape.applying && <ApplyingNotice />}
      {cover.modal}
      {edit.modal}
    </>
  )

  return { folder, openMenu, overlays, coverVersion: cover.version, scrapeQuery: scrape.query }
}
