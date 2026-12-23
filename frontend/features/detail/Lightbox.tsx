import { useEffect, useCallback, useRef } from 'react'
import { createPortal } from 'react-dom'
import { ModalPanel } from '../../components/ModalPanel'

type LightboxImage = string | { src: string; fallback?: string; alt?: string }

interface Props {
  images: LightboxImage[]
  index: number
  onClose: () => void
  onPrev: () => void
  onNext: () => void
}

export default function Lightbox({ images, index, onClose, onPrev, onNext }: Props) {
  const touchStartX = useRef(0)
  const touchStartY = useRef(0)

  const handleKey = useCallback((e: KeyboardEvent) => {
    if (e.key === 'ArrowLeft') onPrev()
    if (e.key === 'ArrowRight') onNext()
  }, [onPrev, onNext])

  useEffect(() => {
    document.addEventListener('keydown', handleKey)
    return () => document.removeEventListener('keydown', handleKey)
  }, [handleKey])

  if (index < 0 || index >= images.length) return null

  const current = images[index]
  const image = typeof current === 'string' ? { src: current, alt: `thumbnail ${index + 1}` } : current

  return createPortal(
    <ModalPanel
      aria-label="看大图"
      onClose={onClose}
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/60 p-4"
      onClick={onClose}
      onTouchStart={(e) => {
        touchStartX.current = e.touches[0].clientX
        touchStartY.current = e.touches[0].clientY
      }}
      onTouchEnd={(e) => {
        const dx = e.changedTouches[0].clientX - touchStartX.current
        const dy = e.changedTouches[0].clientY - touchStartY.current
        if (Math.abs(dx) > Math.abs(dy) && Math.abs(dx) > 60) {
          dx > 0 ? onPrev() : onNext()
        }
      }}
    >
      <button
        onClick={(e) => { e.stopPropagation(); onClose() }}
        className="glass-button absolute right-4 top-4 z-10 h-10 w-10 p-0 text-xl text-white/70 hover:text-white"
        aria-label="关闭灯箱"
      >
        &times;
      </button>

      <span className="glass-chip absolute left-4 top-4 z-10 text-gray-300">
        {index + 1} / {images.length}
      </span>

      {images.length > 1 && (
        <>
          <button
            onClick={(e) => { e.stopPropagation(); onPrev() }}
            className="glass-button absolute left-4 top-1/2 z-10 h-12 w-12 -translate-y-1/2 p-0 text-3xl text-white/70 hover:text-white"
            aria-label="上一张"
          >
            &#8249;
          </button>
          <button
            onClick={(e) => { e.stopPropagation(); onNext() }}
            className="glass-button absolute right-4 top-1/2 z-10 h-12 w-12 -translate-y-1/2 p-0 text-3xl text-white/70 hover:text-white"
            aria-label="下一张"
          >
            &#8250;
          </button>
        </>
      )}

      <img
        src={image.src}
        alt={image.alt || `thumbnail ${index + 1}`}
        className="max-h-[90vh] max-w-[90vw] rounded-3xl object-contain shadow-glass"
        onClick={(e) => e.stopPropagation()}
        onError={(e) => {
          if (image.fallback && (e.currentTarget as HTMLImageElement).src !== image.fallback) {
            ;(e.currentTarget as HTMLImageElement).src = image.fallback
          }
        }}
      />
    </ModalPanel>,
    document.body,
  )
}
