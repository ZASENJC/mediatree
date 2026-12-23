/**
 * The module panel the `/settings` drawer shows (`04-hot-swap.md` §6.1 step 4).
 *
 * > 回退时在 `/settings` 的模块面板中显示"正在使用内置版本"，**不弹窗打扰用户**。
 *
 * Why the shell renders it instead of `features/settings/Settings.tsx`: that file
 * belongs to F4/F5 and is read-only for F3 (`06 §3` red line 1), and the manifest is
 * shell state anyway. The panel therefore docks to the settings drawer's own
 * geometry — it is only rendered while `/settings` is open, so it never appears on
 * a normal page. Below `lg` the drawer covers the whole screen, so the panel would sit
 * on top of the settings themselves; it is hidden there.
 *
 * It shows three things, in this order:
 * 1. which mode is active ("正在使用内置版本" / "正在使用服务器版本") — the literal
 *    copy the spec requires;
 * 2. why the shell fell back, in Chinese, plus the manifest URL;
 * 3. the per-feature table: id, version, source, and whether playback has pinned it.
 *
 * No dialog, no toast, no blocking: a user who never opens `/settings` never sees
 * anything, which is exactly what "不弹窗" asks for.
 */

import { useSyncExternalStore } from 'react'
import type { Shell } from './shell'
import type { ShellManifestStatus } from './manifestState'
import { REASON_DETAIL, REMOTE_MODE_MESSAGE } from './manifestState'

export interface ModuleStatusPanelProps {
  status: ShellManifestStatus
  shell: Shell
}

export function ModuleStatusPanel({ status, shell }: ModuleStatusPanelProps) {
  const usingBuiltin = status.mode === 'builtin'
  const features = useSyncExternalStore(
    shell.subscribeFeatures,
    shell.featuresSnapshot,
    shell.featuresSnapshot,
  )
  const playback = useSyncExternalStore(
    shell.subscribePlayback,
    shell.playbackSnapshot,
    shell.playbackSnapshot,
  )

  return (
    <div
      className="settings-module-panel hidden lg:block fixed bottom-6 left-6 z-[65] w-[min(100vw-3rem,22rem)] p-4 liquid-glass"
      data-mt-module-panel={status.mode}
      role="region"
      aria-label="功能包模块"
    >
      <div className="flex items-start justify-between gap-2">
        <h3 className="text-sm font-semibold text-white">功能包</h3>
        <span
          className={`mt-module-mode rounded-full px-2 py-0.5 text-[11px] ${
            usingBuiltin ? 'bg-apple-yellow/15 text-apple-yellow' : 'bg-apple-mint/15 text-apple-mint'
          }`}
          data-mt-module-mode={status.mode}
        >
          {usingBuiltin ? status.message : REMOTE_MODE_MESSAGE}
        </span>
      </div>

      <p className="mt-1 text-[11px] leading-relaxed text-gray-400">
        {usingBuiltin
          ? `原因：${status.reason ? REASON_DETAIL[status.reason] : '服务器未提供功能包清单'}`
          : `清单版本 ${status.version || '未知'}，共 ${status.featureCount} 个功能包`}
      </p>
      {status.url && (
        <p className="mt-0.5 break-all text-[11px] text-gray-600">{status.url}</p>
      )}

      <ul className="mt-3 space-y-1" aria-label="功能包版本">
        {features.map(feature => (
          <li
            key={feature.id}
            className="flex items-center justify-between gap-2 text-[11px] text-gray-300"
            data-mt-feature-row={feature.id}
          >
            <span className="truncate">
              {feature.id}
              <span className="ml-1 text-gray-600">
                {feature.source === 'builtin' ? '内置' : '服务器'}
              </span>
            </span>
            <span className="shrink-0 tabular-nums text-gray-400">
              {feature.version}
              {feature.pinned && <span className="ml-1 text-apple-yellow">锁定</span>}
            </span>
          </li>
        ))}
      </ul>

      {playback.playing && (
        <p className="mt-3 border-t border-white/10 pt-2 text-[11px] text-apple-yellow">
          播放中，播放器与字幕扩展已锁定在当前版本
        </p>
      )}
    </div>
  )
}
