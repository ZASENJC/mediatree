import { useEffect, useState, useRef, useMemo, useCallback } from 'react'
import { createPortal } from 'react-dom'
import { useNavigate } from 'react-router-dom'
import { api, MediaRoot, LibrarySetting, ScraperInfo, ScraperPlugin, getServerUrl, setServerUrl as saveServerUrl, isNativeApp } from '../../sdk/api'
import { ApiError, errorText } from '../../sdk/api/errors'
import { platformApi, type ServiceModule } from '../../sdk/api/platform'
import { FALLBACK_SCRAPER_OPTIONS, normalizeLibraryScraperOptions } from '../../sdk/scrapers'
import { getUiPrefs, setUiPrefs } from '../../sdk/store'
import { useTasks } from '../../sdk/useTasks'
import { TaskList } from '../../components/TaskList'
import { AutoBackupPanel } from './AutoBackupPanel'
import { BackupPanel } from './BackupPanel'
import { ServicesPanel } from './ServicesPanel'
import { btnDark, btnPrimary, cardClass, inputClass, labelClass, messageClass, OptionRow, sectionTitle, Switch } from './settingsUi'
import { ThemePanel } from './ThemePanel'
import { UpdatePanel } from './UpdatePanel'
import { useLibraryScan, type LibraryScan } from './useLibraryScan'
import { useUpdates } from './useUpdates'

function normalizeScraper(scraper?: string) {
  return scraper === 'tmdb' ? 'tmdb_movie' : (scraper || 'auto')
}

type SettingsTabId = 'general' | 'security' | 'library' | 'scraper' | 'data' | 'tasks' | 'services'

interface SettingsProps {
  open?: boolean
  onClose?: () => void
}

const SETTINGS_TABS: { id: SettingsTabId; label: string }[] = [
  { id: 'general', label: '通用' },
  { id: 'security', label: '账号安全' },
  { id: 'library', label: '媒体库' },
  { id: 'scraper', label: '刮削器' },
  { id: 'data', label: '数据与更新' },
  { id: 'tasks', label: '任务中心' },
  { id: 'services', label: '服务状态' },
]

const SETTINGS_DRAWER_CLOSE_MS = 420

const SCAN_RESULTS: Record<string, string> = {
  done: '刮削完成',
  cancelled: '扫描已取消',
  // 后端用 disabled 表示"刮削器选了不刮削"，扫描本身已完成。
  disabled: '扫描完成（未启用刮削）',
  not_found: '找不到这个媒体库',
}

function ScanProgress({ scan }: { scan: LibraryScan }) {
  if (scan.phase === 'failed') return <span className="text-red-400">{scan.message}</span>
  if (scan.phase === 'finished') {
    return <span className="text-green-400">{SCAN_RESULTS[scan.status] ?? '扫描已结束'}</span>
  }
  const known = scan.phase === 'running' && scan.total > 0
  return (
    <>
      <div className="settings-library-progress">
        <div
          className={"h-full transition-all duration-500 " + (known ? 'bg-apple-blue' : 'animate-pulse bg-apple-yellow')}
          style={{ width: known ? `${Math.round((scan.done / scan.total) * 100)}%` : '100%' }}
        />
      </div>
      <span>
        {scan.phase === 'clearing' ? '清除已有数据...' : known ? `${scan.done}/${scan.total}` : '正在查找影片...'}
      </span>
    </>
  )
}

export default function Settings({ open = true, onClose }: SettingsProps = {}) {
  const nativeApp = isNativeApp()
  const [librariesLoading, setLibrariesLoading] = useState(true)

  const [tmdbToken, setTmdbToken] = useState('')
  const [saving, setSaving] = useState(false)
  const [msg, setMsg] = useState('')
  const [serverUrlInput, setServerUrlInput] = useState(() => getServerUrl())
  const [serverMsg, setServerMsg] = useState('')
  const [hideHomeTitleText, setHideHomeTitleText] = useState(() => getUiPrefs().hideHomeTitleText || false)
  const [showSourceName, setShowSourceName] = useState(() => getUiPrefs().showSourceName || false)
  const [activeTab, setActiveTab] = useState<SettingsTabId>('general')
  const [closing, setClosing] = useState(false)
  const [settingsScrollbarVisible, setSettingsScrollbarVisible] = useState(false)

  const [libraries, setLibraries] = useState<(MediaRoot & { settings?: LibrarySetting })[]>([])
  const [libScraper, setLibScraper] = useState<Record<string, string>>({})
  const [libPasswords, setLibPasswords] = useState<Record<string, string>>({})
  const [libSaving, setLibSaving] = useState<string | null>(null)
  const [libMsg, setLibMsg] = useState('')
  const [scrapers, setScrapers] = useState<ScraperInfo[]>(FALLBACK_SCRAPER_OPTIONS)
  const [plugins, setPlugins] = useState<ScraperPlugin[]>([])
  const [pluginMsg, setPluginMsg] = useState('')
  const [pluginBusy, setPluginBusy] = useState<string | null>(null)
  const libraryScan = useLibraryScan()
  const updates = useUpdates()
  const navigate = useNavigate()
  const tasks = useTasks()
  // 旧后端没有这些接口，对应入口不显示。
  const [services, setServices] = useState<ServiceModule[] | null>(null)
  const [healthSupported, setHealthSupported] = useState(false)
  const tabs = SETTINGS_TABS.filter(tab => {
    if (tab.id === 'tasks') return tasks.supported === true
    if (tab.id === 'services') return services !== null
    return true
  })

  const libraryScraperOptions = useMemo(
    () => normalizeLibraryScraperOptions(scrapers),
    [scrapers],
  )

  // auth
  const [oldUser, setOldUser] = useState('')
  const [oldPass, setOldPass] = useState('')
  const [newUser, setNewUser] = useState('')
  const [newPass, setNewPass] = useState('')
  const [authMsg, setAuthMsg] = useState('')
  const [authSaving, setAuthSaving] = useState(false)

  const closeTimer = useRef<number | null>(null)
  const settingsScrollbarTimer = useRef<number | null>(null)

  const loadScrapers = async () => {
    try {
      const data = await api.scrapers()
      setScrapers(data.items || [])
    } catch {
      setScrapers(FALLBACK_SCRAPER_OPTIONS)
    }
  }

  const loadPlugins = async () => {
    try {
      const data = await api.scraperPlugins()
      setPlugins(data.items || [])
    } catch {
      setPlugins([])
    }
  }

  const reloadScraperState = async () => {
    await Promise.all([loadScrapers(), loadPlugins()])
  }


  useEffect(() => {
    api.getConfig().then(d => {
      setTmdbToken(d.tmdb_access_token || '')
    }).catch(() => {})

    Promise.all([api.mediaRoots(), api.librarySettings()]).then(([rootsData, settings]) => {
      const items = rootsData.items || []
      const settingMap: Record<string, LibrarySetting> = {}
      settings.forEach(s => { settingMap[s.media_root] = s })
      setLibraries(items.map(i => ({ ...i, settings: settingMap[i.path] })))
      const sp: Record<string, string> = {}
      items.forEach(i => {
        sp[i.path] = normalizeScraper(settingMap[i.path]?.scraper)
      })
      setLibScraper(sp)
      if (items.length > 0) {
        platformApi.libraryHealth(items[0].path, true).then(() => setHealthSupported(true), () => {})
      }
    }).catch(error => setLibMsg(`加载失败：${errorText(error)}`)).finally(() => setLibrariesLoading(false))
    platformApi.modules().then(setServices, () => {})

    reloadScraperState()

  }, [])

  const saveGlobal = async () => {
    setSaving(true)
    setMsg('')
    try {
      setUiPrefs({ ...getUiPrefs(), hideHomeTitleText })
      await api.updateConfig({
        tmdb_access_token: tmdbToken,
      })
      setMsg('已保存')
    } catch (error) {
      setMsg(`保存失败：${errorText(error)}`)
    }
    setSaving(false)
  }

  const saveLibrary = async (media_root: string) => {
    setLibSaving(media_root)
    setLibMsg('')
    try {
      await api.saveLibrarySetting({ media_root, scraper: libScraper[media_root] || 'auto' })
      if (libPasswords[media_root]) {
        await api.setLibraryPassword(media_root, libPasswords[media_root])
      }
      setLibMsg('已保存')
    } catch (error) {
      setLibMsg(`保存失败：${errorText(error)}`)
    }
    setLibSaving(null)
  }

  const uploadPlugin = async (file?: File) => {
    if (!file) return
    setPluginBusy('install')
    setPluginMsg('')
    try {
      await api.installScraperPlugin(file)
      await reloadScraperState()
      setPluginMsg('插件已安装，默认未启用')
    } catch (err) {
      setPluginMsg(`插件安装失败：${err instanceof Error ? err.message : '请查看后端日志'}`)
    } finally {
      setPluginBusy(null)
    }
  }

  const togglePlugin = async (plugin: ScraperPlugin) => {
    setPluginBusy(plugin.name)
    setPluginMsg('')
    try {
      if (plugin.enabled) await api.disableScraperPlugin(plugin.name)
      else await api.enableScraperPlugin(plugin.name)
      await reloadScraperState()
      setPluginMsg(plugin.enabled ? '刮削器已停用' : '刮削器已启用')
    } catch (err) {
      setPluginMsg(`操作失败：${err instanceof Error ? err.message : '请查看后端日志'}`)
    } finally {
      setPluginBusy(null)
    }
  }

  const removePlugin = async (plugin: ScraperPlugin) => {
    if (!confirm(`确定删除刮削器 "${plugin.label || plugin.name}"？`)) return
    setPluginBusy(plugin.name)
    setPluginMsg('')
    try {
      await api.deleteScraperPlugin(plugin.name)
      await reloadScraperState()
      setPluginMsg('刮削器已删除')
    } catch (err) {
      setPluginMsg(`删除失败：${err instanceof Error ? err.message : '请确认没有媒体库正在使用该插件'}`)
    } finally {
      setPluginBusy(null)
    }
  }

  const handleChangeAuth = async (e: React.FormEvent) => {
    e.preventDefault()
    setAuthSaving(true)
    setAuthMsg('')
    try {
      await api.changePassword(oldUser, oldPass, newUser, newPass)
      setAuthMsg('密码已更新')
      setOldUser('')
      setOldPass('')
      setNewUser('')
      setNewPass('')
    } catch (error) {
      const wrongPassword = error instanceof ApiError && error.status === 401
      setAuthMsg(wrongPassword ? '更新失败（旧凭证错误）' : `更新失败：${errorText(error)}`)
    }
    setAuthSaving(false)
  }

  const handleSaveServerUrl = () => {
    const normalized = saveServerUrl(serverUrlInput)
    setServerUrlInput(normalized)
    if (!normalized) {
      setServerMsg('请输入服务器地址')
      return
    }
    setServerMsg('服务器地址已保存，正在重新连接...')
    window.setTimeout(() => window.location.reload(), 500)
  }

  const tabButtonClass = "settings-tab-button"

  const requestClose = useCallback(() => {
    if (!onClose || closing) return
    setClosing(true)
    if (closeTimer.current) {
      window.clearTimeout(closeTimer.current)
    }
    closeTimer.current = window.setTimeout(() => {
      closeTimer.current = null
      onClose()
    }, SETTINGS_DRAWER_CLOSE_MS)
  }, [closing, onClose])

  const revealSettingsScrollbar = useCallback(() => {
    setSettingsScrollbarVisible(true)
    if (settingsScrollbarTimer.current) {
      window.clearTimeout(settingsScrollbarTimer.current)
    }
    settingsScrollbarTimer.current = window.setTimeout(() => {
      settingsScrollbarTimer.current = null
      setSettingsScrollbarVisible(false)
    }, 2000)
  }, [])

  useEffect(() => {
    return () => {
      if (closeTimer.current) {
        window.clearTimeout(closeTimer.current)
        closeTimer.current = null
      }
      if (settingsScrollbarTimer.current) {
        window.clearTimeout(settingsScrollbarTimer.current)
        settingsScrollbarTimer.current = null
      }
    }
  }, [])

  useEffect(() => {
    if (!open) return
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        requestClose()
      }
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  }, [open, requestClose])

  if (!open) return null

  const renderGeneralTab = () => (
    <div className="settings-tab-stack">
      {nativeApp && (
        <div className={cardClass}>
          <h2 className={sectionTitle}>服务器</h2>
          <label className={labelClass}>MediaTree 后端地址</label>
          <div className="flex flex-col gap-2 sm:flex-row">
            <input
              type="text"
              value={serverUrlInput}
              onChange={e => setServerUrlInput(e.target.value)}
              placeholder="http://192.168.1.10:27580"
              autoCapitalize="none"
              autoCorrect="off"
              className={inputClass}
            />
            <button type="button" onClick={handleSaveServerUrl} className={btnPrimary + " shrink-0"}>
              保存并重连
            </button>
          </div>
          {serverMsg && (
            <p className={"mt-2 text-xs " + (serverMsg.includes('请输入') ? 'text-red-400' : 'text-green-400')}>{serverMsg}</p>
          )}
        </div>
      )}

      <div className={cardClass}>
        <h2 className={sectionTitle}>界面偏好</h2>
        <div className="settings-option-group">
          <OptionRow title="无字模式" description="开启后首页仅展示影片封面图，隐藏卡片上的标题文字和目录数量。">
            <Switch
              checked={hideHomeTitleText}
              label="无字模式"
              onToggle={() => {
                const v = !hideHomeTitleText
                setHideHomeTitleText(v)
                setUiPrefs({ ...getUiPrefs(), hideHomeTitleText: v })
              }}
            />
          </OptionRow>
          <OptionRow title="使用源文件名称" description="开启后首页媒体库卡片显示源文件夹名称；关闭则显示刮削到的标题。">
            <Switch
              checked={showSourceName}
              label="使用源文件名称"
              onToggle={() => {
                const v = !showSourceName
                setShowSourceName(v)
                setUiPrefs({ ...getUiPrefs(), showSourceName: v })
              }}
            />
          </OptionRow>
        </div>

        <ThemePanel />
      </div>
    </div>
  )

  const renderSecurityTab = () => (
    <div className={cardClass}>
      <h2 className={sectionTitle}>账号安全</h2>
      <form onSubmit={handleChangeAuth} className="space-y-3">
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <div>
            <label className={labelClass}>当前用户名</label>
            <input type="text" value={oldUser} onChange={e => setOldUser(e.target.value)} className={inputClass} />
          </div>
          <div>
            <label className={labelClass}>当前密码</label>
            <input type="password" value={oldPass} onChange={e => setOldPass(e.target.value)} className={inputClass} />
          </div>
        </div>
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <div>
            <label className={labelClass}>新用户名</label>
            <input type="text" value={newUser} onChange={e => setNewUser(e.target.value)} className={inputClass} />
          </div>
          <div>
            <label className={labelClass}>新密码</label>
            <input type="password" value={newPass} onChange={e => setNewPass(e.target.value)} className={inputClass} />
          </div>
        </div>
        {authMsg && (
          <p className={"text-xs " + (authMsg.includes('失败') ? 'text-red-400' : 'text-green-400')}>{authMsg}</p>
        )}
        <button type="submit" disabled={authSaving} className={btnPrimary + " disabled:opacity-50"}>
          {authSaving ? '更新中...' : '修改用户名/密码'}
        </button>
      </form>
    </div>
  )

  const renderLibraryTab = () => (
    <div className={cardClass}>
      <h2 className={sectionTitle}>媒体库</h2>
      <div className="settings-library-list">
        {librariesLoading && (
          <div className="rounded-2xl bg-white/[0.06] p-3 text-xs text-gray-500">
            媒体库加载中...
          </div>
        )}
        {[...libraries].sort((a, b) => a.label.localeCompare(b.label, 'zh-CN')).map((lib) => {
          const scan = libraryScan.scans[lib.path]
          const isScanning = scan?.phase === 'running'
          const isClearing = scan?.phase === 'clearing'
          const selectedScraper = libScraper[lib.path] || 'auto'
          const selectedScraperAvailable = libraryScraperOptions.some(item => item.name === selectedScraper)
          return (
            <div key={lib.path} className="settings-library-card">
              <div className="settings-library-header">
                <div className="settings-library-title-group">
                  <p className="settings-library-title">{lib.label}</p>
                  <p className="settings-library-path">{lib.path}</p>
                </div>
                <span className="settings-library-count">{lib.movie_count} 部</span>
              </div>
              <div className="settings-library-form">
                <label className="settings-library-field settings-library-field-wide">
                  <span>默认刮削器</span>
                  <select
                    value={selectedScraperAvailable ? selectedScraper : ''}
                    onChange={e => setLibScraper(prev => ({ ...prev, [lib.path]: e.target.value }))}
                    disabled={libraryScraperOptions.length === 0}
                    className="glass-input w-full px-2 py-1.5 text-xs text-gray-300"
                  >
                    {libraryScraperOptions.length === 0 ? (
                      <option value="">无可用刮削器</option>
                    ) : (
                      <>
                        {!selectedScraperAvailable && (
                          <option value="" disabled>当前刮削器不可用</option>
                        )}
                        {libraryScraperOptions.map(item => (
                          <option key={item.name} value={item.name}>
                            {item.label || item.name}
                          </option>
                        ))}
                      </>
                    )}
                  </select>
                </label>
                <label className="settings-library-field">
                  <span>访问密码</span>
                  <input
                    type="password"
                    placeholder="留空"
                    value={libPasswords[lib.path] || ''}
                    onChange={e => setLibPasswords(prev => ({ ...prev, [lib.path]: e.target.value }))}
                    className="glass-input w-full px-2 py-1.5 text-xs"
                  />
                </label>
              </div>
              <div className="settings-library-footer">
                <div className="settings-library-status">
                  {scan && <ScanProgress scan={scan} />}
                </div>
                <div className="settings-library-actions">
                  <button
                    type="button"
                    onClick={() => saveLibrary(lib.path)}
                    disabled={libSaving === lib.path}
                    className={btnPrimary + " disabled:opacity-50"}
                  >
                    {libSaving === lib.path ? '...' : '保存'}
                  </button>
                  {healthSupported && (
                    <button
                      type="button"
                      onClick={() => navigate(`/library-health?media_root=${encodeURIComponent(lib.path)}`)}
                      className={btnDark}
                    >
                      健康检查
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => libraryScan.start(lib.path)}
                    disabled={Boolean(isScanning || isClearing)}
                    className={btnDark + " disabled:opacity-50"}
                  >
                    {isClearing ? '清除中...' : isScanning ? '刮削中...' : '重新扫描'}
                  </button>
                </div>
              </div>
              {scan && scan.lines.length > 0 && (
                <div className="mt-2 max-h-48 space-y-0.5 overflow-y-auto rounded-2xl bg-black/35 p-3 font-mono text-[11px] text-gray-400">
                  {scan.lines.map((line, index) => (
                    <div key={index} className="break-all">{line}</div>
                  ))}
                </div>
              )}
            </div>
          )
        })}
      </div>
      {libMsg && (
        <div className={"mt-3 " + messageClass(libMsg)}>{libMsg}</div>
      )}
    </div>
  )

  const renderScraperTab = () => (
    <div className={cardClass}>
      <div className="mb-4 flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className={sectionTitle + " mb-1"}>刮削器</h2>
          <p className="text-xs text-gray-500">TMDB、Javdatabase 和本地刮削器插件设置。</p>
        </div>
        <button type="button" onClick={saveGlobal} disabled={saving} className={btnPrimary + " disabled:opacity-50"}>
          {saving ? '保存中...' : '保存刮削设置'}
        </button>
      </div>
      <div className="space-y-3">
        <div>
          <label className={labelClass}>TMDB 读访问令牌</label>
          <input
            type="password"
            value={tmdbToken}
            onChange={e => setTmdbToken(e.target.value)}
            placeholder="Bearer Token"
            className={inputClass}
          />
          <p className="mt-2 text-xs text-gray-500">
            推荐使用读访问令牌；申请教程见{' '}
            <a
              href="https://zasenjc.github.io/mediatree/guide/configuration#获取-tmdb-读取访问令牌"
              target="_blank"
              rel="noreferrer"
              className="text-apple-blue transition hover:underline"
            >
              配置说明
            </a>
            。
          </p>
        </div>

        <div className="mt-3 border-t border-white/10 pt-3">
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-sm font-semibold text-gray-400">插件管理</h3>
            <label className={btnDark + " cursor-pointer"}>
              {pluginBusy === 'install' ? '安装中...' : '上传插件'}
              <input
                type="file"
                accept=".zip"
                disabled={pluginBusy === 'install'}
                className="hidden"
                onChange={e => {
                  const file = e.target.files?.[0]
                  uploadPlugin(file)
                  e.currentTarget.value = ''
                }}
              />
            </label>
          </div>
          <p className="mb-3 text-xs text-gray-500">
            内置刮削器和上传插件都在这里管理。删除内置刮削器只会从当前配置中隐藏，不会移除应用自带文件。
          </p>
          {pluginMsg && (
            <p className={"mb-3 text-xs " + (pluginMsg.includes('失败') ? 'text-red-400' : 'text-apple-mint')}>
              {pluginMsg}
            </p>
          )}
          <div className="space-y-2">
            {plugins.length === 0 && (
              <div className="rounded-2xl bg-white/[0.06] p-3 text-xs text-gray-500">
                暂无已安装插件
              </div>
            )}
            {plugins.map(plugin => (
              <div key={plugin.name} className="flex flex-wrap items-center gap-3 rounded-2xl bg-white/[0.06] p-3 backdrop-blur-xl">
                <div className="min-w-0 flex-1">
                  <p className="truncate text-sm font-medium text-white">{plugin.label || plugin.name}</p>
                  <p className="mt-0.5 text-xs text-gray-500">
                    {plugin.name} · v{plugin.version} · {plugin.supported_media_types.join(', ') || '通用'}
                  </p>
                  {plugin.description && <p className="mt-1 text-xs text-gray-500">{plugin.description}</p>}
                  {plugin.error && <p className="mt-1 text-xs text-red-400">{plugin.error}</p>}
                </div>
                <span className="rounded-full border border-white/10 bg-white/[0.06] px-2 py-0.5 text-[10px] text-gray-400">
                  {plugin.builtin ? '内置' : '插件'}
                </span>
                <button
                  type="button"
                  onClick={() => togglePlugin(plugin)}
                  disabled={pluginBusy === plugin.name}
                  className={btnDark}
                >
                  {pluginBusy === plugin.name ? '处理中...' : plugin.enabled ? '停用' : '启用'}
                </button>
                <button
                  type="button"
                  onClick={() => removePlugin(plugin)}
                  disabled={pluginBusy === plugin.name}
                  className={btnDark}
                >
                  删除
                </button>
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  )

  const renderDataTab = () => (
    <div className="settings-tab-stack">
      <BackupPanel />
      <AutoBackupPanel />
      <UpdatePanel updates={updates} />
    </div>
  )

  const renderTasksTab = () => (
    <div className={cardClass}>
      <h2 className={sectionTitle}>任务中心</h2>
      <TaskList tasks={tasks.tasks} />
    </div>
  )

  const renderActiveTab = () => {
    switch (activeTab) {
      case 'general':
        return renderGeneralTab()
      case 'security':
        return renderSecurityTab()
      case 'library':
        return renderLibraryTab()
      case 'scraper':
        return renderScraperTab()
      case 'data':
        return renderDataTab()
      case 'tasks':
        return renderTasksTab()
      case 'services':
        return services && <ServicesPanel initial={services} />
      default:
        return renderGeneralTab()
    }
  }

  return createPortal(
    <>
      <div
        className={"settings-drawer-backdrop fixed inset-0 z-[60]" + (closing ? ' is-closing' : '')}
        onClick={requestClose}
      >
        <div className="settings-drawer-shell flex h-full w-full justify-end px-3 py-6 sm:px-4 sm:py-9">
          <div
            className={"settings-drawer-panel liquid-glass flex h-full w-full max-w-[min(100vw-1rem,36rem)] flex-col overflow-hidden rounded-[2rem]" + (closing ? ' is-closing' : '')}
            role="dialog"
            aria-modal="true"
            aria-labelledby="settings-drawer-title"
            onClick={e => e.stopPropagation()}
          >
            <div className="settings-drawer-header flex shrink-0 items-start justify-between gap-4 border-b border-white/10">
              <div className="min-w-0 pr-2">
                <h2 id="settings-drawer-title" className="text-xl font-semibold text-white">设置</h2>
                <p className="mt-1 text-xs text-gray-500">右侧抽屉按标题分组切换，保留在当前页面上方。</p>
              </div>
              <div className="flex shrink-0 items-center gap-2">
                <button type="button" onClick={saveGlobal} disabled={saving} className={btnPrimary + " disabled:opacity-50"}>
                  {saving ? '保存中...' : '保存全部'}
                </button>
                {onClose && (
                  <button
                    type="button"
                    onClick={requestClose}
                    className={btnDark + " h-9 w-9 px-0"}
                    aria-label="关闭设置"
                  >
                    <svg className="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 6l12 12M18 6L6 18" />
                    </svg>
                  </button>
                )}
              </div>
            </div>

            <div className="settings-drawer-body flex min-h-0 flex-1 gap-2">
              <div
                className={"settings-tab-content settings-scroll-content flex min-w-0 flex-1 flex-col gap-4 overflow-y-auto pr-1" + (settingsScrollbarVisible ? ' is-scrolling' : '')}
                onScroll={revealSettingsScrollbar}
              >
                {msg && (
                  <div className={messageClass(msg)}>{msg}</div>
                )}
                <div
                  role="tabpanel"
                  id={"settings-panel-" + activeTab}
                  aria-labelledby={"settings-tab-" + activeTab}
                  className="min-w-0"
                >
                  {renderActiveTab()}
                </div>
                <footer className="mt-project-footer" aria-label="项目信息">
                  <a
                    className="mt-project-footer-link"
                    href="https://github.com/ZASENJC/mediatree"
                    target="_blank"
                    rel="noopener noreferrer"
                    aria-label="打开 GitHub 项目"
                    title="GitHub"
                  >
                    <svg className="mt-project-footer-icon" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                      <path d="M8 0C3.58 0 0 3.67 0 8.2c0 3.63 2.29 6.7 5.47 7.79.4.08.55-.18.55-.4 0-.2-.01-.86-.01-1.56-2.01.38-2.53-.5-2.69-.96-.09-.24-.48-.96-.82-1.15-.28-.16-.68-.55-.01-.56.63-.01 1.08.59 1.23.84.72 1.24 1.87.89 2.33.68.07-.53.28-.89.51-1.1-1.78-.21-3.64-.91-3.64-4.04 0-.89.31-1.62.82-2.19-.08-.21-.36-1.04.08-2.16 0 0 .67-.22 2.2.84A7.4 7.4 0 0 1 8 3.96c.68 0 1.36.09 2 .27 1.53-1.06 2.2-.84 2.2-.84.44 1.12.16 1.95.08 2.16.51.57.82 1.3.82 2.19 0 3.14-1.87 3.83-3.65 4.04.29.26.54.75.54 1.52 0 1.1-.01 1.98-.01 2.25 0 .22.15.48.55.4A8.1 8.1 0 0 0 16 8.2C16 3.67 12.42 0 8 0Z" />
                    </svg>
                    <span>MediaTree · OSS by ZASENJC</span>
                  </a>
                </footer>
              </div>
              <aside
                className={"settings-tab-rail flex shrink-0 flex-col gap-0.5" + (closing ? ' is-closing' : '')}
                role="tablist"
                aria-orientation="vertical"
                aria-label="设置分类"
              >
                {tabs.map(tab => {
                  const active = activeTab === tab.id
                  return (
                    <button
                      key={tab.id}
                      id={"settings-tab-" + tab.id}
                      type="button"
                      role="tab"
                      aria-selected={active}
                      aria-controls={"settings-panel-" + tab.id}
                      onClick={() => setActiveTab(tab.id)}
                      className={tabButtonClass + " " + (active ? 'is-active text-white' : 'text-gray-400 hover:text-white')}
                    >
                      <span className="settings-tab-label">{tab.label}</span>
                    </button>
                  )
                })}
              </aside>
            </div>
          </div>
        </div>
      </div>
    </>,
    document.body,
  )
}
