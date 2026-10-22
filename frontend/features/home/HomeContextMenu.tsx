/**
 * Instance-scoped context menu for the home package.
 *
 * `components/ContextMenu.tsx` keeps the open menu in a **module-level**
 * `activeOnClose` variable (`specs/frontend-inventory.md` §2.1 S8): mounting a
 * second menu closes the first, and the variable outlives whichever page opened
 * it. A feature package may not own that (`03-contracts.md` §9: every listener
 * has to be released by `dispose()`), so the home package gets its own instance:
 *
 * - no module-level state at all — two home roots cannot close each other's menu;
 * - `document` listeners are registered through `ctx.lifetime`, so
 *   `lifetime.stats().listeners` returns to zero after `dispose()`;
 * - the "ignore clicks until the menu is placed" deferral is a single
 *   `requestAnimationFrame` created by the package's frame scheduler instead of a
 *   bare `setTimeout(…, 0)` (B11 §4.1 lists that timer as a leak candidate).
 *
 * The look is byte-identical to `components/ContextMenu.tsx` on purpose: this is
 * a lifetime fix, not a redesign.
 */

import { useEffect, useLayoutEffect, useRef, useState } from 'react'

export interface HomeContextMenuItem {
  label: string
  danger?: boolean
  onClick: () => void
}

export interface HomeContextMenuDeps {
  /** `ctx.lifetime.addEventListener`. */
  addEventListener(
    target: EventTarget,
    type: string,
    cb: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ): void
  /** `FrameScheduler.request`. */
  requestFrame(cb: (timestamp: number) => void): number
}

export interface HomeContextMenuProps {
  x: number
  y: number
  items: HomeContextMenuItem[]
  onClose: () => void
  deps: HomeContextMenuDeps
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

export default function HomeContextMenu({ x, y, items, onClose, deps }: HomeContextMenuProps) {
  const ref = useRef<HTMLDivElement>(null)
  const [pos, setPos] = useState({ x, y })
  const [hoverIdx, setHoverIdx] = useState(-1)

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
    // Defer one frame so the click that opened the menu cannot immediately close
    // it. The frame belongs to the package's scheduler: disposing mid-frame
    // cancels the registration of the listeners as well.
    let armed = false
    deps.requestFrame(() => {
      armed = true
      const handler = () => onClose()
      deps.addEventListener(document, 'click', handler)
      deps.addEventListener(document, 'contextmenu', handler)
    })
    return () => {
      armed = false
    }
  }, [deps, onClose])

  return (
    <div ref={ref} role="menu" style={{ ...containerStyle, left: pos.x, top: pos.y }}>
      {items.map((item, i) => (
        <button
          key={i}
          role="menuitem"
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
