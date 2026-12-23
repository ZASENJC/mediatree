import { useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import { ModalPanel } from '../../components/ModalPanel'
import { api } from '../../sdk/api'
import { errorText } from '../../sdk/api/errors'
import { safeHtml } from './safeHtml'

export function ChangelogModal({ version, onClose }: { version: string; onClose: () => void }) {
  const [html, setHtml] = useState<string | null>(null)
  const [error, setError] = useState('')

  useEffect(() => {
    let cancelled = false
    Promise.all([api.getChangelog(version), import('marked')])
      .then(([changelog, { marked }]) => marked.parse(changelog.body || '没有读到这个版本的更新日志，请稍后再试'))
      .then(
        text => { if (!cancelled) setHtml(safeHtml(text)) },
        failure => { if (!cancelled) setError(errorText(failure, '无法获取更新日志')) },
      )
    return () => { cancelled = true }
  }, [version])

  return createPortal(
    <div
      className="fixed inset-0 z-[70] flex items-center justify-center bg-black/40 p-4 backdrop-blur-2xl"
      onClick={onClose}
    >
      <ModalPanel
        className="glass-modal flex max-h-[80vh] w-full max-w-2xl flex-col rounded-3xl"
        aria-label="更新日志"
        onClose={onClose}
        onClick={e => e.stopPropagation()}
      >
        <div className="flex shrink-0 items-center justify-between border-b border-white/10 p-5">
          <h3 className="text-lg font-semibold text-white">更新日志 — {version}</h3>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭更新日志"
            className="inline-flex h-8 w-8 items-center justify-center rounded-full border border-white/10 text-gray-400 transition-colors hover:bg-white/10 hover:text-white"
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>
          </button>
        </div>
        <div className="flex-1 overflow-y-auto p-5">
          {error ? (
            <p className="text-sm text-red-400">{error}</p>
          ) : html === null ? (
            <div className="flex items-center justify-center py-12">
              <div className="animate-pulse text-sm text-gray-400">加载中...</div>
            </div>
          ) : (
            <div
              className="changelog-md text-sm leading-relaxed text-gray-300"
              dangerouslySetInnerHTML={{ __html: html }}
            />
          )}
        </div>
      </ModalPanel>
    </div>,
    document.body,
  )
}
