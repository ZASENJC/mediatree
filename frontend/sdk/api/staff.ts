import type { StaffEntry, StaffMember } from './types'

/**
 * DIFF-061 helper.
 *
 * The same `cast` / `crew` column arrives in two different shapes depending on
 * the endpoint:
 *
 * | endpoint | shape |
 * |---|---|
 * | `/api/detail/{id}` | parsed `StaffMember[]` |
 * | `/api/movies`, `/api/favorites`, `/api/search`, `/api/recent-watched`, `/api/review-queue` | raw JSON **string** |
 * | `/api/folder/specials` | `[]` |
 *
 * The fix approved in DIFF-061 is **not** to decode in the backend or in the
 * transport layer — that would make list responses differ from the Python
 * baseline and the A6 corpus would catch it immediately. It is to type the two
 * shapes honestly (`MovieDetail` vs `MovieListItem`) and require an explicit
 * call to `staffList()` when a component genuinely needs an array.
 *
 * Malformed JSON yields `[]` rather than throwing: a single bad row must not
 * break a whole list page.
 */
export function staffList(entry: StaffEntry): StaffMember[] {
  if (!entry) return []
  if (Array.isArray(entry)) return entry.filter(isStaffMember)
  if (typeof entry !== 'string') return []
  const trimmed = entry.trim()
  if (!trimmed) return []
  try {
    const parsed: unknown = JSON.parse(trimmed)
    if (!Array.isArray(parsed)) return []
    return parsed.filter(isStaffMember)
  } catch {
    return []
  }
}

function isStaffMember(value: unknown): value is StaffMember {
  return !!value && typeof value === 'object' && typeof (value as StaffMember).name === 'string'
}
