import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { moveInMenu, useFocusScope } from '../../sdk/useFocusScope'

export interface HomeContextMenuItem {
  label: string
  danger?: boolean
  onClick: () => void
}

export interface HomeContextMenuProps {
  x: number
  y: number
  items: HomeContextMenuItem[]
  onClose: () => void
}

const containerStyle: React.CSSProperties = {
  position: 'fixed',
  zIndex: 100,
  background: 'rgba(8, 10, 18, 0.72)',
  border: '1px solid rgba(255, 255, 255, 0.14)',
  borderRadius: 18,
  boxShadow: '0 24px 80px rgba(0,0,0,0.42), inset 0 1px 0 rgba(255,255,255,0.10)',
  backdropFilter: 'blur(24px) saturate(160%)',
  padding: '6px',
  minWidth: 132,
}

const itemBase: React.CSSProperties = {
  display: 'block',
  width: '100%',
  textAlign: 'left',
  padding: '7px 12px',
  fontSize: 14,
  borderRadius: 12,
  background: 'transparent',
  border: 'none',
  cursor: 'pointer',
  color: '#d1d5db',
  transition: 'background 0.15s, color 0.15s',
}

const itemHover: React.CSSProperties = {
  background: 'rgba(255,255,255,0.12)',
  color: '#fff',
}

const itemDanger: React.CSSProperties = {
  ...itemBase,
  color: '#fb7185',
}

const itemDangerHover: React.CSSProperties = {
  background: 'rgba(255,55,95,0.16)',
  color: '#fecdd3',
}

export default function HomeContextMenu({ x, y, items, onClose }: HomeContextMenuProps) {
  const ref = useRef<HTMLDivElement>(null)
  const [pos, setPos] = useState({ x, y })
  const [hoverIdx, setHoverIdx] = useState(-1)
  useFocusScope(ref, onClose)

  useLayoutEffect(() => {
    if (ref.current) {
      const rect = ref.current.getBoundingClientRect()
      let nx = x
      let ny = y
      if (nx + rect.width > window.innerWidth) nx = window.innerWidth - rect.width - 8
      if (ny + rect.height > window.innerHeight) ny = window.innerHeight - rect.height - 8
      setPos({ x: nx, y: ny })
    }
  }, [x, y])

  useEffect(() => {
    // 等一帧，免得打开菜单的那次点击又把它关掉。
    const frame = requestAnimationFrame(() => {
      document.addEventListener('click', onClose)
      // 捕获阶段先关旧菜单，在另一张卡片上右键才能打开新的。
      document.addEventListener('contextmenu', onClose, true)
    })
    return () => {
      cancelAnimationFrame(frame)
      document.removeEventListener('click', onClose)
      document.removeEventListener('contextmenu', onClose, true)
    }
  }, [onClose])

  return (
    <div ref={ref} role="menu" tabIndex={-1} onKeyDown={moveInMenu} style={{ ...containerStyle, left: pos.x, top: pos.y }}>
      {items.map((item, i) => (
        <button
          key={i}
          role="menuitem"
          data-autofocus={i === 0 || undefined}
          onClick={e => {
            e.stopPropagation()
            item.onClick()
            onClose()
          }}
          onMouseEnter={() => setHoverIdx(i)}
          onMouseLeave={() => setHoverIdx(-1)}
          style={(() => {
            if (item.danger) {
              return hoverIdx === i ? { ...itemDanger, ...itemDangerHover } : itemDanger
            }
            return hoverIdx === i ? { ...itemBase, ...itemHover } : itemBase
          })()}
        >
          {item.label}
        </button>
      ))}
    </div>
  )
}
