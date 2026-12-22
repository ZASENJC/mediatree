import { useMemo, useState } from 'react'
import {
  BUILTIN_THEMES,
  getActiveThemeName,
  getAvailableThemes,
  getCustomThemes,
  importCustomThemes,
  parseThemeImportContent,
  removeCustomTheme,
  setActiveTheme,
  type ThemePackage,
} from '../../sdk/theme'
import { btnDark, btnPrimary } from './settingsUi'

export function ThemePanel() {
  const [customThemes, setCustomThemes] = useState<ThemePackage[]>(() => getCustomThemes())
  const [activeThemeName, setActiveThemeName] = useState(() => getActiveThemeName())
  const [themeMsg, setThemeMsg] = useState('')

  const themeOptions = useMemo(
    () => getAvailableThemes(customThemes),
    [customThemes],
  )

  const refreshCustomThemes = () => {
    setCustomThemes(getCustomThemes())
  }

  const chooseTheme = (name: string) => {
    const applied = setActiveTheme(name)
    setActiveThemeName(applied.name)
    setThemeMsg(`已切换到 ${applied.label}`)
  }

  const importThemeFile = async (file?: File) => {
    if (!file) return
    setThemeMsg('')
    try {
      const result = parseThemeImportContent(await file.text(), file.name)
      const importedThemes = importCustomThemes(result.themes)
      refreshCustomThemes()
      const nextName = result.activeTheme && result.themes.some(theme => theme.name === result.activeTheme)
        ? result.activeTheme
        : result.themes[result.themes.length - 1]?.name
      if (nextName) {
        const applied = setActiveTheme(nextName)
        setActiveThemeName(applied.name)
      }
      setThemeMsg(`已导入 ${importedThemes.length} 个外观主题`)
    } catch (err) {
      setThemeMsg(`主题导入失败：${err instanceof Error ? err.message : '文件格式错误'}`)
    }
  }

  const deleteTheme = (theme: ThemePackage) => {
    if (theme.builtin) return
    if (!confirm(`确定删除主题 "${theme.label}"？`)) return
    removeCustomTheme(theme.name)
    refreshCustomThemes()
    if (activeThemeName === theme.name) {
      const applied = setActiveTheme(BUILTIN_THEMES[0].name)
      setActiveThemeName(applied.name)
    }
    setThemeMsg('主题已删除')
  }

  return (
    <div className="mt-4 border-t border-white/10 pt-4">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-white">外观主题</h3>
          <p className="mt-0.5 text-xs text-gray-500">导入主题文件即可更换整体外观。主题只保存在此浏览器。</p>
        </div>
        <label className={btnPrimary + " cursor-pointer"}>
          导入主题
          <input
            type="file"
            accept=".json,application/json"
            className="hidden"
            onChange={e => {
              importThemeFile(e.target.files?.[0])
              e.currentTarget.value = ''
            }}
          />
        </label>
      </div>
      {themeMsg && (
        <p className={"mb-3 text-xs " + (themeMsg.includes('失败') ? 'text-red-400' : 'text-apple-mint')}>
          {themeMsg}
        </p>
      )}
      <div className="settings-theme-grid">
        {themeOptions.map(theme => {
          const active = theme.name === activeThemeName
          const colorSchemeLabel = theme.colorScheme === 'light'
            ? '浅色外观'
            : theme.colorScheme === 'auto'
              ? '跟随系统'
              : '深色外观'
          return (
            <div
              key={theme.name}
              className={"settings-theme-card " + (active ? 'is-active' : '')}
            >
              <div className="settings-theme-card-header">
                <span
                  className="settings-theme-card-dot"
                  style={{ background: theme.tokens['--mt-color-accent'] || '#0A84FF' }}
                />
                <div className="settings-theme-card-copy">
                  <div className="settings-theme-card-heading">
                    <p className="settings-theme-card-title">{theme.label}</p>
                    <p className="settings-theme-card-meta">
                      {theme.builtin ? '内置主题' : '自定义主题'} · {colorSchemeLabel}
                    </p>
                  </div>
                  <p className="settings-theme-card-desc">
                    {theme.description || '使用这套主题外观。'}
                  </p>
                </div>
              </div>
              <div className="settings-theme-card-actions">
                <button
                  type="button"
                  onClick={() => chooseTheme(theme.name)}
                  disabled={active}
                  className={(active ? btnPrimary : btnDark) + " px-2 py-1 text-[11px] disabled:opacity-70"}
                >
                  {active ? '使用中' : '切换'}
                </button>
                {!theme.builtin && (
                  <button
                    type="button"
                    onClick={() => deleteTheme(theme)}
                    className={btnDark + " px-2 py-1 text-[11px]"}
                  >
                    删除
                  </button>
                )}
              </div>
            </div>
          )
        })}
      </div>
    </div>
  )
}
