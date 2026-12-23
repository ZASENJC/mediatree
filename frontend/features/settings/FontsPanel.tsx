import { useCallback, useEffect, useState } from 'react'
import { api, type SubtitleFont } from '../../sdk/api'
import { errorText } from '../../sdk/api/errors'
import { notifySubtitleFontsChanged } from '../../sdk/subtitleFonts'
import { formatBytes } from '../../sdk/time'
import { btnDark, cardClass, ErrorNote, messageClass, sectionTitle } from './settingsUi'

const FORMATS = ['.ttf', '.otf', '.ttc', '.woff', '.woff2']

const isSystem = (font: SubtitleFont) => font.name.startsWith('system/')
const fileName = (font: SubtitleFont) => font.name.replace(/^system\//, '')
const label = (font: SubtitleFont) => font.family || fileName(font)

function FontInfo({ font }: { font: SubtitleFont }) {
  return (
    <div className="min-w-0 flex-1 basis-40">
      <p className="truncate text-sm font-medium text-white">{label(font)}</p>
      <p className="mt-0.5 truncate text-xs text-gray-500" title={fileName(font)}>{formatBytes(font.size)} · {fileName(font)}</p>
    </div>
  )
}

function SystemFonts({ fonts }: { fonts: SubtitleFont[] }) {
  if (fonts.length === 0) return null
  return (
    <details className="mt-3 text-xs text-gray-400">
      <summary className="cursor-pointer">系统自带的字体（{fonts.length} 个，不能删除）</summary>
      <ul className="mt-2 space-y-2">
        {fonts.map(font => <li key={font.name} className="flex rounded-2xl bg-white/[0.06] p-3"><FontInfo font={font} /></li>)}
      </ul>
    </details>
  )
}

export function FontsPanel() {
  const [fonts, setFonts] = useState<SubtitleFont[] | null>(null)
  const [loadError, setLoadError] = useState('')
  const [busy, setBusy] = useState<'upload' | 'delete' | null>(null)
  const [message, setMessage] = useState('')

  const reload = useCallback(async () => {
    try {
      setFonts((await api.subtitleFonts()).fonts)
      setLoadError('')
    } catch (error) {
      setLoadError(`字体列表加载失败：${errorText(error)}`)
    }
  }, [])
  useEffect(() => { void reload() }, [reload])

  const uploaded = fonts?.filter(font => !isSystem(font)) ?? []

  const change = async (kind: 'upload' | 'delete', action: () => Promise<string>) => {
    setBusy(kind)
    setMessage('')
    try {
      setMessage(await action())
      notifySubtitleFontsChanged()
    } catch (error) {
      setMessage(`${kind === 'upload' ? '上传' : '删除'}失败：${errorText(error)}`)
    }
    await reload()
    setBusy(null)
  }

  const upload = (file: File) => {
    if (!FORMATS.some(format => file.name.toLowerCase().endsWith(format))) {
      setMessage(`上传失败：只支持 ${FORMATS.join('、')} 格式的字体`)
      return
    }
    if (uploaded.some(font => font.name === file.name) && !confirm(`已经有“${file.name}”，要用新文件替换吗？`)) return
    void change('upload', async () => `已上传“${(await api.uploadFont(file)).family || file.name}”`)
  }

  const remove = (font: SubtitleFont) => {
    if (!confirm(`确定删除字体“${label(font)}”？用到它的字幕会改用其他字体显示。`)) return
    void change('delete', async () => {
      await api.deleteFont(font.name)
      return `已删除“${label(font)}”`
    })
  }

  return (
    <div className={cardClass}>
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <h2 className={sectionTitle}>字幕字体</h2>
        <label className={btnDark + (busy ? ' pointer-events-none opacity-50' : ' cursor-pointer')}>
          {busy === 'upload' ? '上传中...' : '上传字体'}
          <input
            type="file"
            accept={FORMATS.join(',')}
            disabled={busy !== null}
            className="hidden"
            onChange={e => {
              const file = e.target.files?.[0]
              e.currentTarget.value = ''
              if (file) upload(file)
            }}
          />
        </label>
      </div>
      <p className="mb-3 text-xs text-gray-500">
        ASS / SSA 特效字幕缺字，或想显示原本的字体时上传。支持 {FORMATS.join('、')}，单个文件不超过 128 MB。
      </p>
      {message && <div className={messageClass(message) + ' mb-3'} role="status">{message}</div>}
      {loadError && <ErrorNote>{loadError}</ErrorNote>}
      {fonts && uploaded.length === 0 && (
        <div className="rounded-2xl bg-white/[0.06] p-3 text-xs text-gray-500">还没有上传字体</div>
      )}
      <ul className="space-y-2">
        {uploaded.map(font => (
          <li key={font.name} className="flex flex-wrap items-center gap-2 rounded-2xl bg-white/[0.06] p-3">
            <FontInfo font={font} />
            <button type="button" onClick={() => remove(font)} disabled={busy !== null} aria-label={`删除 ${label(font)}`} className={btnDark}>删除</button>
          </li>
        ))}
      </ul>
      <SystemFonts fonts={fonts?.filter(isSystem) ?? []} />
    </div>
  )
}
