import { useState } from 'react'
import { createPortal } from 'react-dom'
import CoverPickerModal from '../../components/CoverPickerModal'
import { errorText } from '../../sdk/api/errors'
import type { FolderActionProps } from './folderActions'
import type { AlternativeCover } from './homeApi'

/** 更换整个文件夹的封面或背景。`refresh` 直接换上新列表，不显示“加载中”。 */
export function useFolderCover({ runtime, folder, load, refresh }: FolderActionProps & { refresh: () => Promise<void> }) {
  const { ctx, api } = runtime
  const [open, setOpen] = useState(false)
  const [covers, setCovers] = useState<AlternativeCover[]>([])
  const [backdrops, setBackdrops] = useState<AlternativeCover[]>([])
  /** 换过封面后加进图片地址，避开浏览器缓存的旧图。 */
  const [version, setVersion] = useState(0)

  const show = async () => {
    try {
      const { movies } = await api.movies({ folder: folder.path, media_root: folder.mediaRoot, limit: 1 })
      if (!movies || movies.length === 0) {
        ctx.ui.toast('目录下无影片')
        return
      }
      const found = (await api.getAlternativeCovers(movies[0].id)).covers || []
      setCovers(found)
      const remote = found.filter(cover => cover.source !== 'local')
      api
        .fetchSearchBackdrops(remote.map(cover => ({ source_id: '', source: cover.source, poster_url: cover.url })))
        .then(data =>
          setBackdrops(
            (data.backdrops || []).flatMap(item => (item.backdrop_url ? [{ url: item.backdrop_url, source: item.source }] : [])),
          ),
        )
        .catch(() => {})
      setOpen(true)
    } catch (error) {
      ctx.ui.toast(errorText(error, '读取备用封面失败'))
    }
  }

  const selectCover = async (url: string) => {
    try {
      await api.changeFolderCover(folder.path, folder.mediaRoot, url)
      runtime.clearCache()
      await refresh()
      setVersion(v => v + 1)
      setOpen(false)
      ctx.ui.toast('封面已更新')
    } catch (error) {
      ctx.ui.toast(errorText(error, '更换封面失败'))
    }
  }

  const selectBackdrop = (url: string) => {
    api
      .changeFolderBackdrop(folder.path, folder.mediaRoot, url)
      .then(() => {
        ctx.ui.toast('背景图已更新')
        setVersion(v => v + 1)
        setOpen(false)
        void load()
      })
      .catch(error => ctx.ui.toast(errorText(error, '背景图更新失败')))
  }

  const modal = open && createPortal(
    <div className="fixed inset-0 z-[70] flex items-center justify-center bg-black/40 p-4 backdrop-blur-2xl">
      <CoverPickerModal
        title={`更换封面与背景: ${folder.name}`}
        subtitle="选择封面图或背景图应用到该目录下所有影片"
        covers={covers}
        backdrops={backdrops}
        onSelectCover={selectCover}
        onSelectBackdrop={selectBackdrop}
        onClose={() => setOpen(false)}
      />
    </div>,
    document.body,
  )

  return { show, version, modal }
}
