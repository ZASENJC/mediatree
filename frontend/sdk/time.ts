/** 后端的时间可能是毫秒数，也可能是 ISO 字符串；无效值返回 `null`。 */
export function parseTime(value: string | number | null | undefined): Date | null {
  if (value === null || value === undefined || value === '') return null
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? null : date
}

export function formatTime(value: string | number | null | undefined, empty = '—'): string {
  const date = parseTime(value)
  if (!date) return empty
  return date.toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' })
}

export function formatBytes(size: number | null | undefined): string {
  if (!size || size <= 0) return '大小未知'
  if (size < 1024 ** 2) return `${(size / 1024).toFixed(1)} KB`
  if (size < 1024 ** 3) return `${(size / 1024 ** 2).toFixed(1)} MB`
  return `${(size / 1024 ** 3).toFixed(2)} GB`
}
