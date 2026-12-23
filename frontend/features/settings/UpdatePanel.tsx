import { useState } from 'react'
import type { UpdateStatus, VersionEntry } from '../../sdk/api/types'
import { ChangelogModal } from './ChangelogModal'
import { btnDark, btnPrimary, cardClass, sectionTitle } from './settingsUi'
import {
  compareVersions,
  formatPackageSize,
  getDockerUpdateGuide,
  getDockerUpdateShortError,
  isRunning,
  normalizeVersion,
  sourceLabel,
  statusLabel,
  statusNotice,
} from './updateText'
import type { Updates } from './useUpdates'

const VISIBLE_VERSIONS = 3

function askSwitch(updates: Updates, { version, name }: NonNullable<Updates['switchTo']>) {
  if (confirm(`切换到${name}？服务会自动重启，媒体库、观看记录和设置都不会变。`)) void updates.rollback(version)
}

/** 与正在运行的版本相比，正数表示更新。 */
const positionOf = (v: VersionEntry, { result }: Updates) =>
  compareVersions(v.version, result?.effective_version || result?.current_version)

/** 正在进行的更新若属于这个版本，返回它的进度。 */
function progressFor(updates: Updates, v: VersionEntry): UpdateStatus | null {
  const { progress } = updates
  if (!progress || progress.status === 'idle' || progress.status === 'success') return null
  if (positionOf(v, updates) === 0) return null
  const target = normalizeVersion(progress.version)
  const matches = target === normalizeVersion(v.version)
    || (v.requires_image_update && target === normalizeVersion(v.required_image_version || v.version))
  return matches ? progress : null
}

function VersionCard({ v, isLatest, updates, onShowChangelog }: {
  v: VersionEntry
  isLatest: boolean
  updates: Updates
  onShowChangelog: () => void
}) {
  const name = v.display_version || v.version
  const versionKey = normalizeVersion(v.version)
  const dockerTargetVersion = v.required_image_version || v.version
  const versionPosition = positionOf(v, updates)
  const isCurrent = versionPosition === 0
  const isOlderVersion = versionPosition < 0
  const activeUpdate = progressFor(updates, v)
  const isDockerUpdate = Boolean(activeUpdate && (activeUpdate.update_type === 'docker-image' || v.requires_image_update))
  const isAppUpdate = Boolean(activeUpdate && !isDockerUpdate)
  const progressPercent = activeUpdate?.total
    ? Math.min(100, Math.round((activeUpdate.downloaded / activeUpdate.total) * 100))
    : 0
  const switchTo = !isCurrent && updates.switchTo?.version === versionKey ? updates.switchTo : null
  const performing = normalizeVersion(updates.performing || '') === versionKey
  const isBusy = performing || Boolean(activeUpdate && activeUpdate.status !== 'error')
  const dockerErrorGuide = activeUpdate?.status === 'error' ? getDockerUpdateGuide(activeUpdate.message) : ''

  const askPackage = () => {
    if (confirm('确定要' + (isOlderVersion ? '回滚到' : '切换到') + ' ' + name + ' 吗？容器将自动重启。')) {
      void updates.installPackage(v.version, isOlderVersion)
    }
  }
  const askImage = () => {
    if (confirm('确定要执行完整镜像更新到 ' + dockerTargetVersion + ' 吗？该操作需要已挂载 Docker socket。')) {
      void updates.installImage(v.version, dockerTargetVersion)
    }
  }

  return (
    <div className="settings-update-card space-y-3 rounded-2xl bg-white/[0.06] p-3 backdrop-blur-xl">
      <div className="settings-update-summary">
        <div className="settings-update-title">
          <div className="settings-update-version-row">
            <p className="settings-update-version text-sm font-semibold text-white">
              {v.display_version || v.version}
            </p>
            {isCurrent && (
              <span className="inline-flex items-center rounded-full border border-white/20 bg-white/10 px-2 py-0.5 text-[10px] text-gray-400">
                当前
              </span>
            )}
            {!isCurrent && isLatest && (
              <span className="inline-flex items-center rounded-full border border-green-400/30 bg-green-500/15 px-2 py-0.5 text-[10px] text-green-400">
                最新
              </span>
            )}
          </div>
          {v.published_at && (
            <p className="settings-update-date text-xs text-gray-500">
              {new Date(v.published_at).toLocaleDateString('zh-CN')}
            </p>
          )}
        </div>
        <p className="settings-update-meta text-[11px] text-gray-500">
          <span className={"inline-flex rounded-full border px-2 py-0.5 " + (v.requires_image_update ? 'border-apple-yellow/30 bg-apple-yellow/10 text-apple-yellow' : 'border-apple-mint/30 bg-apple-mint/10 text-apple-mint')}>
            {v.requires_image_update ? '需要完整镜像更新' : '应用包更新'}
          </span>
          {!v.requires_image_update && (
            <span>{formatPackageSize(v.size)}</span>
          )}
        </p>
        {v.reason && (
          <p className="settings-update-reason text-xs text-gray-400">{v.reason}</p>
        )}
      </div>
      <div className="settings-update-actions flex flex-wrap items-center gap-2">
        <button
          type="button"
          onClick={onShowChangelog}
          className="text-xs text-apple-blue transition-colors hover:text-white"
        >
          更新日志
        </button>
        {switchTo ? (
          <button
            type="button"
            onClick={() => askSwitch(updates, switchTo)}
            disabled={isBusy}
            className={btnDark + " px-2 py-1 text-xs disabled:opacity-50"}
          >
            {isOlderVersion ? (performing ? '回滚中...' : '回滚此版本') : (performing ? '切换中...' : '切换到此版本')}
          </button>
        ) : !isCurrent && !v.requires_image_update ? (
          <button
            type="button"
            onClick={askPackage}
            disabled={isBusy}
            className={btnPrimary + " px-2 py-1 text-xs disabled:opacity-50"}
          >
            {performing
              ? (isOlderVersion ? '回滚中...' : '更新中...')
              : (isOlderVersion ? '回滚此版本' : '下载并更新')}
          </button>
        ) : !isCurrent && v.requires_image_update ? (
          <button
            type="button"
            onClick={askImage}
            disabled={isBusy}
            title={v.reason || '该版本需要完整镜像更新'}
            className={btnDark + " px-2 py-1 text-xs disabled:opacity-50"}
          >
            {performing ? '更新中...' : '完整镜像更新'}
          </button>
        ) : null}
      </div>

      {isAppUpdate && activeUpdate && (
        <div className="rounded-2xl bg-black/20 p-3 text-xs text-gray-300">
          <div className="mb-2 flex items-center justify-between gap-3">
            <span>{statusLabel(activeUpdate.status)}</span>
            <span className="text-gray-500">
              {activeUpdate.total > 0 ? String(progressPercent) + '%' : ''}
            </span>
          </div>
          <div className="h-1.5 overflow-hidden rounded-full bg-white/10">
            <div
              className={"h-full rounded-full transition-all " + (activeUpdate.status === 'error' ? 'bg-red-400' : activeUpdate.total > 0 ? 'bg-apple-blue' : 'animate-pulse bg-apple-blue')}
              style={{ width: activeUpdate.total > 0 ? String(progressPercent) + '%' : '100%' }}
            />
          </div>
          {activeUpdate.message && (
            <p className={activeUpdate.status === 'error' ? 'mt-2 text-red-400' : 'mt-2 text-gray-500'}>
              {activeUpdate.message}
            </p>
          )}
        </div>
      )}

      {isDockerUpdate && activeUpdate && (
        <div className="settings-update-log max-h-48 space-y-0.5 overflow-y-auto rounded-2xl bg-black/35 p-3 font-mono text-[11px] text-gray-400">
          <div className={activeUpdate.status === 'error' ? 'mb-1 text-red-400' : 'mb-1 text-gray-300'}>
            {statusLabel(activeUpdate.status)}
            {(dockerErrorGuide || activeUpdate.message) ? ' · ' + (dockerErrorGuide || getDockerUpdateShortError(activeUpdate.message)) : ''}
          </div>
          {activeUpdate.status === 'error' ? null : (activeUpdate.logs || []).length > 0 ? (
            activeUpdate.logs!.map((line, logIndex) => (
              <div key={logIndex} className="break-all">{line}</div>
            ))
          ) : (
            <div>等待 Docker 输出...</div>
          )}
        </div>
      )}
    </div>
  )
}

export function UpdatePanel({ updates }: { updates: Updates }) {
  const { checking, result, installed, message, progress, switchTo, check } = updates
  const [changelogVersion, setChangelogVersion] = useState<string | null>(null)
  const versions = (result?.versions || []).slice(0, VISIBLE_VERSIONS)
  const imageUpdateFailed = progress?.status === 'error' && progress.update_type === 'docker-image'
  // 镜像更新失败时处理办法显示在版本卡片里，这里不重复。
  const dockerUpdateGuide = imageUpdateFailed
    ? ''
    : getDockerUpdateGuide((progress?.status === 'error' && progress.message) || message)
  const notice = statusNotice(progress)
  // 版本卡片或上面的消息已经写着的不再重复。
  const showNotice = notice && !dockerUpdateGuide && !message.includes(notice)
    && !versions.some(v => progressFor(updates, v))

  return (
    <div className={cardClass}>
      <div className="mb-4 flex items-center justify-between gap-3">
        <h2 className={sectionTitle + " mb-0"}>更新</h2>
        <button
          type="button"
          onClick={() => check()}
          disabled={checking}
          className={btnDark}
        >
          {checking ? '检查中...' : '检查更新'}
        </button>
      </div>

      <div className="mb-3 grid grid-cols-1 gap-2 text-xs text-gray-500 sm:grid-cols-3">
        <div className={"flex flex-wrap items-center gap-x-3 gap-y-1.5" + (switchTo || progress?.rollback_note ? " sm:col-span-3" : "")}>
          <p>
            当前版本：
            <span className="font-medium text-white">
              {installed?.current_version || '...'}
            </span>
          </p>
          {switchTo && (
            <button
              type="button"
              onClick={() => askSwitch(updates, switchTo)}
              disabled={updates.performing !== null || isRunning(progress?.status)}
              className={btnDark + " px-2 py-1 text-xs disabled:opacity-50"}
            >
              {updates.performing === switchTo.version || progress?.status === 'restarting' ? '切换中...' : `切换到${switchTo.name}`}
            </button>
          )}
          {!switchTo && progress?.rollback_note && <p>{progress.rollback_note}</p>}
        </div>
        <p>
          运行来源：
          <span className="font-medium text-white">
            {sourceLabel(installed?.current_source)}
          </span>
        </p>
        <p>
          镜像内置版本：
          <span className="font-medium text-white">
            {installed?.base_version || '...'}
          </span>
        </p>
      </div>

      {result?.latest_sync_warning && (
        <div className="mb-3 rounded-2xl bg-apple-yellow/10 px-3 py-2 text-xs text-apple-yellow">
          <p className="font-medium text-apple-yellow">DockerHub latest 尚未同步</p>
          <p className="mt-1 text-yellow-100/90">
            {result.latest_sync_warning.message}
          </p>
          <p className="mt-2 rounded-xl bg-black/20 px-2 py-1 font-mono text-[11px] leading-relaxed text-yellow-100">
            {result.latest_sync_warning.action}
          </p>
        </div>
      )}

      {message && !dockerUpdateGuide && (
        <p className={"mb-3 text-xs " + (message.includes('失败') ? 'text-red-400' : message.includes('最新') ? 'text-apple-mint' : 'text-apple-yellow')}>
          {message}
        </p>
      )}

      {showNotice && (
        <p className={"mb-3 break-words text-xs " + (progress?.status === 'error' ? 'text-red-400' : 'text-apple-yellow')}>
          {notice}
        </p>
      )}

      {dockerUpdateGuide && (
        <div className="mb-3 rounded-2xl bg-red-500/10 px-3 py-2 text-xs text-red-200">
          {dockerUpdateGuide}
        </div>
      )}

      {versions.length > 0 && (
        <div className="settings-update-list">
          {versions.map((v, index) => (
            <VersionCard
              key={v.version}
              v={v}
              isLatest={index === 0 && Boolean(result?.has_update)}
              updates={updates}
              onShowChangelog={() => setChangelogVersion(v.display_version || v.version)}
            />
          ))}
        </div>
      )}
      {changelogVersion && <ChangelogModal version={changelogVersion} onClose={() => setChangelogVersion(null)} />}
    </div>
  )
}
