import type { ScraperInfo, ScrapeSourceError } from '../sdk/api/types'
import { scraperLabel } from '../sdk/scrapers'

/** 搜索候选时出错的来源，每个一行，说明原因。 */
export function ScrapeErrors({ errors, options }: { errors?: ScrapeSourceError[]; options: ScraperInfo[] }) {
  if (!errors?.length) return null
  return (
    <ul role="alert" className="mb-3 space-y-1 rounded-2xl border border-amber-400/20 bg-amber-400/10 px-3 py-2 text-xs text-amber-200">
      {errors.map((item, i) => <li key={i}>{scraperLabel(item.scraper, options)}：{item.detail}</li>)}
    </ul>
  )
}
