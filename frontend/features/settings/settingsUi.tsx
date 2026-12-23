import type { ReactNode } from 'react'
import type { LibrarySetting, ScraperInfo, ScraperPlugin } from '../../sdk/api/types'
import { scraperLabel } from '../../sdk/scrapers'

export const cardClass = "settings-section"
export const sectionTitle = "settings-section-title"
export const labelClass = "mb-1.5 block text-xs font-medium text-gray-500"
export const inputClass = "glass-input w-full px-3 py-1.5 text-xs"
const btnClass = "inline-flex items-center justify-center rounded-full px-3 py-1.5 text-xs transition-all disabled:pointer-events-none disabled:opacity-50"
export const btnPrimary = btnClass + " border border-apple-blue/40 bg-apple-blue/80 text-white shadow-glow hover:bg-apple-blue"
export const btnDark = btnClass + " border border-white/10 bg-white/[0.08] text-gray-300 hover:bg-white/[0.14] hover:text-white"

export const messageClass = (message: string) => (
  "rounded-2xl p-3 text-xs " +
  (message.includes('失败')
    ? 'bg-red-500/10 text-red-300'
    : 'bg-apple-mint/10 text-apple-mint')
)

export function ErrorNote({ children }: { children: ReactNode }) {
  return <div className="rounded-2xl bg-red-500/10 p-3 text-xs text-red-300" role="alert">{children}</div>
}

export function Switch({ checked, label, disabled, onToggle }: {
  checked: boolean
  label: string
  disabled?: boolean
  onToggle: () => void
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={onToggle}
      className={"relative inline-flex h-7 w-12 shrink-0 items-center rounded-full transition-colors duration-200 focus:outline-none disabled:opacity-50 " + (checked ? 'bg-apple-blue' : 'bg-white/15')}
    >
      <span
        className={"inline-block h-5 w-5 transform rounded-full bg-white shadow-md transition-transform duration-200 " + (checked ? 'translate-x-6' : 'translate-x-1')}
      />
    </button>
  )
}

export function OptionRow({ title, description, children }: {
  title: string
  description: string
  children: ReactNode
}) {
  return (
    <div className="settings-option-row">
      <div className="settings-row-copy">
        <p className="text-sm font-medium text-white">{title}</p>
        <p className="mt-0.5 text-xs text-gray-500">{description}</p>
      </div>
      <div className="settings-option-control">
        {children}
      </div>
    </div>
  )
}

/** 上传的插件要访问的网站，启用之前就能看到。 */
export function PluginSites({ hosts }: { hosts?: string[] }) {
  if (!hosts) return null
  return (
    <p className="mt-1 break-words text-xs text-gray-400">
      {hosts.length > 0 ? `可以访问：${hosts.join('、')}（包括子域名）` : '不访问任何网站'}
    </p>
  )
}

/** 媒体库原来选的刮削器不能用时，说明原因和现在用的是哪个。 */
export function ScraperFallback({ setting, plugins, options }: {
  setting?: LibrarySetting
  plugins: ScraperPlugin[]
  options: ScraperInfo[]
}) {
  const name = setting?.scraper_fallback_from
  if (!name) return null
  const plugin = plugins.find(item => item.name === name)
  return (
    <p role="status" className="mt-3 break-words rounded-2xl border border-amber-400/20 bg-amber-400/10 px-3 py-2 text-xs text-amber-200">
      原来选的刮削器“{plugin?.label || scraperLabel(name, options)}”不能用了，现在改用“{scraperLabel(setting.scraper, options)}”。
      {plugin?.error && `${plugin.error}。`}影片和已有资料不受影响。保存后不再提示。
    </p>
  )
}
