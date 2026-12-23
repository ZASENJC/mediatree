import type { MouseEvent } from 'react'
import { createPortal } from 'react-dom'
import { ModalPanel } from '../../components/ModalPanel'
import { ScrapeErrors } from '../../components/ScrapeErrors'
import type { ManualScraperName, ScrapeSearchResult, ScraperInfo } from '../../sdk/api/types'
import { normalizeScraperOptions } from '../../sdk/scrapers'
import type { FolderScrape } from './useFolderScrape'

const SOURCE_COLORS: Record<string, string> = {
  tmdb: 'border-apple-blue/25 bg-apple-blue/15 text-apple-blue',
  bangumi: 'border-apple-pink/25 bg-apple-pink/15 text-apple-pink',
}

const linkAction = (action: () => void) => (e: MouseEvent) => {
  e.preventDefault()
  e.stopPropagation()
  action()
}

function ResultCard({ result, scrape }: { result: ScrapeSearchResult; scrape: FolderScrape }) {
  const backdrop = scrape.backdropOf(result)
  return (
    <div className="glass-card overflow-hidden transition-all hover:border-apple-blue/40 hover:shadow-glow">
      <button type="button" className="block w-full cursor-pointer" onClick={() => scrape.apply(result)}>
        <div className="aspect-[2/3] bg-white/[0.04]">
          {result.poster_url ? (
            <img src={result.poster_url} alt={result.title} className="h-full w-full object-cover" />
          ) : (
            <div className="flex h-full w-full items-center justify-center p-2 text-center text-xs text-gray-600">
              {result.title}
            </div>
          )}
        </div>
      </button>
      <div className="p-2">
        <p className="truncate text-xs font-medium text-white">{result.title}</p>
        <p className="mt-0.5 text-[10px] text-gray-500">
          <span
            className={`inline-block rounded-full border px-1.5 py-0.5 text-[9px] ${
              SOURCE_COLORS[result.source] ?? 'border-apple-mint/25 bg-apple-mint/15 text-apple-mint'
            }`}
          >
            {result.source}
          </span>{' '}
          {result.year}
          {result.original_title ? ` · ${result.original_title}` : ''}
        </p>
        <div className="mt-1.5 flex gap-1">
          <a
            href="#"
            onClick={linkAction(() => void scrape.apply(result))}
            className="flex-1 rounded-full border border-apple-blue/20 bg-apple-blue/10 px-1 py-0.5 text-center text-[10px] text-apple-blue hover:bg-apple-blue/20"
          >
            应用
          </a>
          {backdrop && (
            <a
              href="#"
              onClick={linkAction(() => scrape.applyBackdrop(backdrop))}
              className="rounded-full border border-white/10 bg-white/[0.08] px-1.5 py-0.5 text-[10px] text-gray-400 hover:text-white"
            >
              选背景
            </a>
          )}
        </div>
      </div>
    </div>
  )
}

function SearchBar({ scrape, options }: { scrape: FolderScrape; options: ScraperInfo[] }) {
  return (
    <div className="mb-4 flex flex-col gap-2 sm:flex-row">
      <input
        type="text"
        value={scrape.query}
        onChange={e => scrape.changeQuery(e.target.value)}
        onKeyDown={e => {
          if (e.key === 'Enter') void scrape.search()
        }}
        placeholder="搜索关键词"
        data-autofocus
        className="glass-input flex-1 px-3 py-2 text-sm"
      />
      <select
        value={scrape.source}
        onChange={e => scrape.setSource(e.target.value as ManualScraperName)}
        className="glass-input px-3 py-2 text-sm text-gray-300"
      >
        {options.map(option => (
          <option key={option.name} value={option.name}>
            {option.label}
          </option>
        ))}
      </select>
      <button onClick={scrape.search} disabled={scrape.searching} className="glass-button-primary px-4 py-2 text-sm">
        {scrape.searching ? '搜索中...' : '搜索'}
      </button>
    </div>
  )
}

export function FolderScrapeModal({ scrape, folderName, scrapers, allowJavdatabase }: {
  scrape: FolderScrape
  folderName: string
  scrapers: ScraperInfo[]
  allowJavdatabase: boolean
}) {
  const { results, errors } = scrape.found
  return createPortal(
    <div className="fixed inset-0 z-[70] flex items-center justify-center bg-black/40 p-4 backdrop-blur-2xl">
      <ModalPanel aria-label={`手动刮削目录：${folderName}`} onClose={scrape.close} className="glass-modal max-h-[85vh] w-full max-w-3xl overflow-y-auto p-4 sm:p-5">
        <h2 className="mb-1 text-lg font-bold text-white">手动刮削目录: {folderName}</h2>
        <p className="mb-4 text-xs text-gray-500">搜索关键词，选择结果应用到整个目录</p>
        <SearchBar scrape={scrape} options={normalizeScraperOptions(scrapers, allowJavdatabase)} />
        <ScrapeErrors errors={errors} options={scrapers} />
        {results.length > 0 && (
          <>
            <p className="mb-2 text-xs text-gray-500">
              共 {results.length} 个结果，点击应用元数据，长按/右键查看封面和背景图可选
            </p>
            <div className="grid max-h-[50vh] grid-cols-2 gap-3 overflow-y-auto sm:grid-cols-3">
              {results.map((result, i) => <ResultCard key={i} result={result} scrape={scrape} />)}
            </div>
          </>
        )}
        <div className="mt-4 flex gap-3">
          <button onClick={scrape.close} className="glass-button flex-1 py-2 text-sm text-gray-300">
            取消
          </button>
        </div>
      </ModalPanel>
    </div>,
    document.body,
  )
}

export function ApplyingNotice() {
  return (
    <div className="fixed bottom-3 left-3 right-3 z-[60] rounded-3xl bg-black/60 p-4 shadow-glass backdrop-blur-2xl sm:bottom-4 sm:left-auto sm:right-4 sm:w-72">
      <div className="flex items-center justify-between gap-3">
        <div>
          <p className="text-sm font-medium text-white">正在应用刮削结果...</p>
          <p className="mt-1 text-xs text-gray-500">更新目录元数据和封面</p>
        </div>
        <div className="h-4 w-4 animate-spin rounded-full border-2 border-apple-blue border-t-transparent" />
      </div>
    </div>
  )
}
