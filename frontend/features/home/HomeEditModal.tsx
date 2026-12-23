/**
 * Instance-scoped edit dialog for the home package.
 *
 * The shared `components/EditModal.tsx` calls `api.editMovie()` from the shell's
 * endpoint barrel, which a feature package may not import (`03-contracts.md` §9).
 * The folder page passes its own `onSave`, so this copy is the home page's
 * version: it always saves through the injected `onSave`, which the package wires
 * to `ctx.api`. Markup, labels and the Chinese copy are unchanged.
 */

import { useState } from 'react'
import { createPortal } from 'react-dom'
import { ModalPanel } from '../../components/ModalPanel'
import type { Movie } from '../../sdk/api/types'
import { errorText } from '../../sdk/api/errors'

export interface HomeEditFields {
  [key: string]: string | number | undefined
  title?: string
  code?: string
  actress?: string
  release_date?: string
  duration?: number
}

interface Props {
  movie: Movie
  onClose: () => void
  onSaved: () => void
  onSave: (fields: HomeEditFields) => Promise<void>
}

export default function HomeEditModal({ movie, onClose, onSaved, onSave }: Props) {
  const [title, setTitle] = useState(movie.title || '')
  const [code, setCode] = useState(movie.code || '')
  const [actress, setActress] = useState(movie.actress || '')
  const [releaseDate, setReleaseDate] = useState(movie.release_date || '')
  const [duration, setDuration] = useState(movie.duration || 0)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault()
    setSaving(true)
    setError('')
    try {
      await onSave({
        title: title || undefined,
        code: code || undefined,
        actress: actress || undefined,
        release_date: releaseDate || undefined,
        duration: duration || undefined,
      })
      onSaved()
      onClose()
    } catch (error) {
      setError(errorText(error, '保存失败'))
    }
    setSaving(false)
  }

  return createPortal(
    <div className="fixed inset-0 z-[70] flex items-center justify-center bg-black/40 p-4 backdrop-blur-2xl">
      <ModalPanel aria-label="编辑影片信息" onClose={onClose} className="glass-modal w-full max-w-md p-5 sm:p-6">
        <div className="mb-5">
          <p className="text-xs uppercase tracking-[0.22em] text-apple-blue/70">Edit</p>
          <h2 className="mt-1 text-xl font-semibold tracking-tight text-white">编辑影片信息</h2>
        </div>
        <form onSubmit={handleSave} className="space-y-3">
          <label className="block">
            <span className="mb-1.5 block text-xs text-gray-500">标题</span>
            <input
              type="text"
              value={title}
              onChange={e => setTitle(e.target.value)}
              className="glass-input w-full px-3 py-2 text-sm"
            />
          </label>
          <label className="block">
            <span className="mb-1.5 block text-xs text-gray-500">番号/标识</span>
            <input
              type="text"
              value={code}
              onChange={e => setCode(e.target.value)}
              className="glass-input w-full px-3 py-2 text-sm"
            />
          </label>
          <label className="block">
            <span className="mb-1.5 block text-xs text-gray-500">演员</span>
            <input
              type="text"
              value={actress}
              onChange={e => setActress(e.target.value)}
              className="glass-input w-full px-3 py-2 text-sm"
            />
          </label>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label className="block">
              <span className="mb-1.5 block text-xs text-gray-500">发行日</span>
              <input
                type="text"
                value={releaseDate}
                onChange={e => setReleaseDate(e.target.value)}
                placeholder="YYYY-MM-DD"
                className="glass-input w-full px-3 py-2 text-sm"
              />
            </label>
            <label className="block">
              <span className="mb-1.5 block text-xs text-gray-500">时长(分钟)</span>
              <input
                type="number"
                value={duration || ''}
                onChange={e => setDuration(Number(e.target.value))}
                className="glass-input w-full px-3 py-2 text-sm"
              />
            </label>
          </div>
          {error && <p className="rounded-2xl bg-red-500/10 px-3 py-2 text-xs text-red-300">{error}</p>}
          <div className="flex gap-3 pt-2">
            <button type="button" onClick={onClose} className="glass-button flex-1 py-2">
              取消
            </button>
            <button type="submit" disabled={saving} className="glass-button-primary flex-1 py-2">
              {saving ? '保存中...' : '保存'}
            </button>
          </div>
        </form>
      </ModalPanel>
    </div>,
    document.body,
  )
}
