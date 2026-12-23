export interface ModuleInfo {
  label: string
  description: string
}

/** 面向用户的服务名称。键是后端模块 id。 */
const MODULES: Record<string, ModuleInfo> = {
  catalog: { label: '媒体库浏览', description: '首页、文件夹、详情和搜索' },
  'user-state': { label: '播放进度与收藏', description: '记录播放进度、收藏、已看和标签' },
  scan: { label: '扫描', description: '查找媒体文件夹里新增和移走的影片' },
  watcher: { label: '自动监控', description: '文件有变化时自动触发扫描' },
  metadata: { label: '刮削', description: '联网获取标题、简介、演员和封面信息' },
  artwork: { label: '封面图片', description: '下载、压缩并显示封面和剧照' },
  'media-probe': { label: '媒体信息', description: '识别视频时长、编码和内嵌字幕' },
  playback: { label: '播放', description: '视频播放与转码' },
  subtitles: { label: '字幕', description: '读取字幕、转换格式和管理字体' },
  backup: { label: '备份与恢复', description: '导出、恢复数据和自动备份' },
  updater: { label: '更新', description: '检查并安装新版本' },
  host: { label: '主程序', description: '管理其他服务的启动和配置' },
  gateway: { label: '访问入口', description: '处理登录和所有页面请求' },
  storaged: { label: '数据存储', description: '保存媒体库数据' },
  'plugin-runner': { label: '刮削插件', description: '运行刮削来源插件' },
}

export function moduleInfo(id: string): ModuleInfo {
  const known = MODULES[id]
  if (known) return known
  if (id.startsWith('plugin-')) return { label: `刮削插件 ${id.slice(7)}`, description: '单个刮削来源' }
  return { label: id, description: '' }
}
