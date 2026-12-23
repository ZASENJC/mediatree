import { useEffect, useState, type ReactNode } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { LibraryPasswordModal } from '../../components/LibraryPasswordModal'
import { LoadFailure } from '../../components/LoadFailure'
import { api, getActiveLibrary, type MediaRoot } from '../../sdk/api'
import { isAbortError, isUnsupported } from '../../sdk/api/errors'
import { platformApi, type HealthItem, type LibraryHealth } from '../../sdk/api/platform'
import { formatBytes } from '../../sdk/time'

type Category = keyof LibraryHealth['counts']

const CATEGORIES: Array<{ id: Category; label: string; hint: string }> = [
  { id: 'duplicates', label: '重复影片', hint: '同一部影片或同一集有多个文件，可以只保留一份。' },
  { id: 'missing_episodes', label: '疑似缺集', hint: '同一季的集号不连续，中间可能少了文件。' },
  { id: 'unscraped', label: '未刮削', hint: '还没有标题、简介等信息，可在影片上右键“手动刮削”。' },
  { id: 'missing_cover', label: '缺封面', hint: '没有可用的封面图，可在影片上右键“更换封面”。' },
  { id: 'pending_review', label: '待确认', hint: '自动匹配把握不大，请核对信息是否正确。' },
]

const folderUrl = (folder: string, mediaRoot: string) =>
  `/folder?${new URLSearchParams({ path: folder, media_root: mediaRoot })}`

/** `[3, 4, 5, 9]` → `3–5、9`。 */
function episodeRanges(episodes: number[]): string {
  const ranges: Array<[number, number]> = []
  for (const episode of episodes) {
    const last = ranges[ranges.length - 1]
    if (last && episode === last[1] + 1) last[1] = episode
    else ranges.push([episode, episode])
  }
  return ranges.map(([from, to]) => (from === to ? from : `${from}–${to}`)).join('、')
}

function MovieRow({ item }: { item: HealthItem }) {
  return (
    <li>
      <Link
        to={`/detail/${item.id}`}
        className="flex items-center gap-3 rounded-2xl bg-white/[0.05] px-3 py-2.5 transition-colors hover:bg-white/[0.1]"
      >
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-medium text-white">{item.title || item.code || item.path}</p>
          <p className="mt-0.5 break-all text-xs text-gray-500">{item.path}</p>
        </div>
        {item.size ? <span className="shrink-0 text-xs text-gray-400">{formatBytes(item.size)}</span> : null}
        <span className="shrink-0 text-gray-500" aria-hidden="true">›</span>
      </Link>
    </li>
  )
}

const MovieRows = ({ items }: { items: HealthItem[] }) => (
  <ul className="space-y-2">{items.map(item => <MovieRow key={item.id} item={item} />)}</ul>
)

function Duplicates({ groups }: { groups: NonNullable<LibraryHealth['duplicates']> }) {
  return (
    <div className="space-y-5">
      {groups.map(group => (
        <section key={group.key}>
          <h3 className="mb-2 text-sm font-semibold text-white">
            {group.title}<span className="ml-2 text-xs font-normal text-gray-500">{group.movies.length} 个文件</span>
          </h3>
          <MovieRows items={group.movies} />
        </section>
      ))}
    </div>
  )
}

function MissingEpisodes({ groups, mediaRoot }: {
  groups: NonNullable<LibraryHealth['missing_episodes']>
  mediaRoot: string
}) {
  return (
    <ul className="space-y-2">
      {groups.map(group => (
        <li key={`${group.folder}|${group.season}`}>
          <Link
            to={folderUrl(group.folder, mediaRoot)}
            className="flex items-center gap-3 rounded-2xl bg-white/[0.05] px-3 py-2.5 transition-colors hover:bg-white/[0.1]"
          >
            <div className="min-w-0 flex-1">
              <p className="truncate text-sm font-medium text-white">
                {group.title}{group.season !== null && ` · 第 ${group.season} 季`}
              </p>
              <p className="mt-0.5 text-xs text-apple-yellow">可能缺第 {episodeRanges(group.missing)} 集</p>
              <p className="mt-0.5 text-xs text-gray-500">现有 {group.present.length} 集</p>
            </div>
            <span className="shrink-0 text-gray-500" aria-hidden="true">›</span>
          </Link>
        </li>
      ))}
    </ul>
  )
}

function CategoryContent({ report, category }: { report: LibraryHealth; category: Category }) {
  const total = report.counts[category]
  if (total === 0) return <p className="py-10 text-center text-sm text-gray-500">没有发现这类问题</p>
  let shown: number
  let content: ReactNode
  if (category === 'duplicates') {
    const groups = report.duplicates ?? []
    shown = groups.length
    content = <Duplicates groups={groups} />
  } else if (category === 'missing_episodes') {
    const groups = report.missing_episodes ?? []
    shown = groups.length
    content = <MissingEpisodes groups={groups} mediaRoot={report.media_root} />
  } else {
    const items = report[category] ?? []
    shown = items.length
    content = <MovieRows items={items} />
  }
  return (
    <>
      {content}
      {shown < total && <p className="mt-3 text-center text-xs text-gray-500">共 {total} 项，这里显示前 {shown} 项</p>}
    </>
  )
}

/** 在这里输过密码的媒体库；点开影片再返回时不用重输。 */
const unlocked = new Set<string>()

/** 顶栏正在用的媒体库，切换过去时已经验证过。 */
const isOpen = (library: MediaRoot) =>
  !library.locked || library.path === getActiveLibrary() || unlocked.has(library.path)

const Note = ({ children }: { children: ReactNode }) => (
  <div className="glass-panel px-6 py-16 text-center text-sm text-gray-400">{children}</div>
)

export default function LibraryHealthPage() {
  const [params, setParams] = useSearchParams()
  const [libraries, setLibraries] = useState<MediaRoot[] | null>(null)
  const [report, setReport] = useState<LibraryHealth | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [attempt, setAttempt] = useState(0)
  const [, setUnlockCount] = useState(0)
  const requested = libraries?.find(library => library.path === params.get('media_root'))
  const opened = libraries?.filter(isOpen) ?? []
  const current = opened.find(library => library === requested)
    ?? opened.find(library => library.path === getActiveLibrary())
    ?? opened[0]
  const mediaRoot = current?.path ?? ''
  const selected = CATEGORIES.find(item => item.id === params.get('type'))

  useEffect(() => {
    let cancelled = false
    setError(null)
    api.mediaRoots().then(
      data => { if (!cancelled) setLibraries(data.items || []) },
      reason => { if (!cancelled) setError(reason) },
    )
    return () => { cancelled = true }
  }, [attempt])

  useEffect(() => {
    if (!mediaRoot) return
    const request = new AbortController()
    setReport(null)
    setError(null)
    platformApi.libraryHealth(mediaRoot, false, request.signal).then(setReport, reason => {
      if (!isAbortError(reason)) setError(reason)
    })
    return () => request.abort()
  }, [mediaRoot, attempt])

  const change = (next: Record<string, string>) =>
    setParams({ media_root: mediaRoot, ...(selected ? { type: selected.id } : {}), ...next }, { replace: true })

  // 没选过分类时，先看第一个有问题的。
  const active = selected ?? CATEGORIES.find(item => report && report.counts[item.id] > 0) ?? CATEGORIES[0]

  const onUnlocked = (path: string) => {
    unlocked.add(path)
    setUnlockCount(count => count + 1)
  }

  return (
    <div className="home-aligned-page space-y-5">
      {requested && !isOpen(requested) && (
        <LibraryPasswordModal
          key={requested.path}
          target={requested}
          onOk={onUnlocked}
          onCancel={() => change({})}
        />
      )}
      <div className="home-section-header flex-wrap gap-3">
        <div>
          <h2 className="home-section-title">媒体库健康检查</h2>
          <p className="mt-1 text-xs text-gray-500">找出重复、缺集和信息不全的影片，点击可直接查看。</p>
        </div>
        {libraries && (libraries.length > 1 || opened.length < libraries.length) && (
          <select
            aria-label="选择媒体库"
            value={mediaRoot}
            onChange={e => change({ media_root: e.target.value })}
            className="glass-input max-w-full px-3 py-2 text-sm text-gray-300"
          >
            {!current && <option value="" disabled>选择媒体库</option>}
            {libraries.map(library => <option key={library.path} value={library.path}>{library.label}</option>)}
          </select>
        )}
      </div>

      {error && isUnsupported(error) ? (
        <Note>当前服务器版本不支持健康检查，更新后即可使用</Note>
      ) : error ? (
        <LoadFailure error={error} onRetry={() => setAttempt(value => value + 1)} />
      ) : libraries && !current ? (
        <Note>{libraries.length > 0 ? '媒体库设了密码，选择媒体库并输入密码后才能查看' : '还没有添加媒体库'}</Note>
      ) : !report ? (
        <div className="glass-panel animate-pulse px-6 py-16 text-center text-sm text-gray-400">正在检查媒体库...</div>
      ) : (
        <div className="glass-panel p-4 sm:p-5">
          <div className="flex flex-wrap gap-2" role="tablist" aria-label="问题分类">
            {CATEGORIES.map(category => (
              <button
                key={category.id}
                type="button"
                role="tab"
                aria-selected={category.id === active.id}
                onClick={() => change({ type: category.id })}
                className={`rounded-full px-3 py-1.5 text-xs font-medium transition-all ${
                  category.id === active.id ? 'bg-apple-blue/80 text-white shadow-glow' : 'bg-white/[0.06] text-white/80 hover:bg-white/[0.12]'
                }`}
              >
                {category.label} ({report.counts[category.id]})
              </button>
            ))}
          </div>
          <p className="my-4 text-xs text-gray-500">{active.hint}</p>
          <CategoryContent report={report} category={active.id} />
        </div>
      )}
    </div>
  )
}
