/** 两种后端里仍是英文的原因；新后端的其余说明已经是完整的中文，可能接在后面。 */
const REASONS: [RegExp, string][] = [
  [/media root is missing \(.*?\)/, '找不到媒体库的文件夹'],
  [/media root is not a directory/, '媒体库的路径不是文件夹'],
  [/media root is unreadable \(.*\)/, '媒体库的文件夹无法读取'],
  [/media root is reachable but no media files were found.* still has records/, '媒体库的文件夹里没有找到视频'],
  [/(\d+) of (\d+) files disappeared at once.* partially unavailable/, '$2 部影片里有 $1 部的文件这次没找到'],
]
const KEPT = '影片记录已保留。请检查磁盘是否已挂载，然后重新扫描。'

/** 扫描没有清理找不到文件的影片时，告诉用户原因；没有这回事或后端没有这个字段时返回空。 */
export function scanNotice(reason?: string | null): string {
  if (!reason) return ''
  for (const [pattern, text] of REASONS) {
    if (pattern.test(reason)) return reason.replace(pattern, `${text}，${KEPT}`)
  }
  return /[\u4e00-\u9fff]/.test(reason) ? reason : `有影片的文件这次没找到，${KEPT}`
}
