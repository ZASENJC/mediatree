import type { AnchorHTMLAttributes, MouseEvent } from 'react'

/** 卡片里的链接：直接点在应用内打开，按住 Ctrl 等键时交给浏览器开新标签页。 */
export function CardLink({ onOpen, className = '', ...props }: AnchorHTMLAttributes<HTMLAnchorElement> & {
  href: string
  onOpen: (e: MouseEvent<HTMLAnchorElement>) => void
}) {
  return (
    <a
      {...props}
      className={`card-link ${className}`}
      onClick={e => {
        if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return
        e.preventDefault()
        onOpen(e)
      }}
    />
  )
}
