import { useCallback, useEffect, useRef, useState } from 'react'
import { api, clearCache, type UpdateCheckResult, type UpdateStatus } from '../../sdk/api'
import { ApiError, errorText } from '../../sdk/api/errors'
import { dismissUpdate } from '../../sdk/store'
import { isDockerSetupError, isRunning, normalizeVersion, switchTarget, type InstalledVersion } from './updateText'

const POLL_MS = 1500

type UpdateType = 'app-package' | 'docker-image'

/** 更新请求本身失败；与"服务重启导致连接中断"区分开。 */
function requestFailed(error: unknown): boolean {
  return error instanceof ApiError || !(error instanceof TypeError)
}

function reloadPage() {
  clearCache()
  window.location.reload()
}

/** 更新状态放在设置页顶层：切换标签时下载进度和重启后的自动刷新不能中断。 */
export function useUpdates() {
  const [checking, setChecking] = useState(true)
  const [result, setResult] = useState<UpdateCheckResult | null>(null)
  const [performing, setPerforming] = useState<string | null>(null)
  const [message, setMessage] = useState('')
  const [progress, setProgress] = useState<UpdateStatus | null>(null)
  const [local, setLocal] = useState<InstalledVersion | null>(null)
  const [rollbackVersion, setRollbackVersion] = useState('')
  const timer = useRef(0)

  const stopPolling = useCallback(() => {
    window.clearInterval(timer.current)
    timer.current = 0
  }, [])

  const applyStatus = useCallback((status: UpdateStatus) => {
    setProgress(status)
    // 重启期间后端已经指向下一次的目标，等重启完再更新按钮。
    if (status.status !== 'restarting') setRollbackVersion((status.can_rollback && status.rollback_version) || '')
  }, [])

  const startPolling = useCallback((targetVersion: string) => {
    stopPolling()
    const target = normalizeVersion(targetVersion)
    let failures = 0
    let restarted = false
    const poll = async () => {
      try {
        const status = await api.updateStatus()
        failures = 0
        applyStatus(status)
        if (status.status === 'error') {
          setMessage(isDockerSetupError(status.message) ? '' : `更新失败: ${status.message || '未知错误'}`)
          stopPolling()
        } else if (status.status === 'success') {
          if (!target || normalizeVersion(status.version) === target) reloadPage()
          else if (restarted) {
            setMessage(`切换失败: 服务重启后仍在运行 ${status.version}`)
            stopPolling()
          }
        } else if (status.status === 'restarting') {
          // 新版本启动后仍是这个状态，确认能正常工作才算成功，之前还可能退回。
          restarted = true
        }
      } catch {
        failures++
        if (failures === 40) setMessage('服务重启中，请稍后手动刷新页面查看最新版本')
      }
    }
    void poll()
    timer.current = window.setInterval(poll, POLL_MS)
  }, [applyStatus, stopPolling])

  const check = useCallback(async () => {
    setChecking(true)
    setMessage('正在检查更新...')
    // 这两项不用联网，不等 GitHub。
    api.getVersion().then(info => setLocal({ ...info, current_version: info.version })).catch(() => {})
    api.updateStatus().then(status => {
      applyStatus(status)
      // 更新时离开过页面，回来后接着等结果。
      if (isRunning(status.status) && !timer.current) startPolling(status.version)
    }).catch(() => {})
    try {
      const checked = await api.checkForUpdates()
      setResult(checked)
      // 读不到版本列表时后端照样返回成功，只是列表为空，这时不能说已是最新。
      setMessage(checked.has_update ? `发现新版本 ${checked.versions[0]?.display_version || ''}`
        : checked.versions.length > 0 && !checked.error ? '已是最新版本'
        : `检查更新失败：${checked.error || '没有读到版本列表，请检查服务器能否访问 GitHub'}`)
    } catch (error) {
      setMessage(`检查更新失败：${errorText(error, '请稍后再试')}`)
      setResult(null)
    }
    setChecking(false)
  }, [applyStatus, startPolling])

  useEffect(() => {
    void check()
    return stopPolling
  }, [check, stopPolling])

  const begin = (key: string, status: UpdateStatus['status'], version: string, text: string, type: UpdateType) => {
    setPerforming(key)
    setMessage('')
    setProgress({ status, version, downloaded: 0, total: 0, message: text, update_type: type, logs: [] })
  }

  /** 请求没有被接受：撤掉假的进度，否则按钮会一直是灰的。 */
  const abandon = () => {
    stopPolling()
    setProgress(null)
  }

  const rollback = async (version: string) => {
    begin(version, 'restarting', version, '正在切换版本...', 'app-package')
    try {
      const res = await api.rollbackUpdate()
      if (res.ok === false) throw new Error((res as { error?: string }).error || '没有可切换的版本')
      setMessage(res.message || '正在切换版本，服务会自动重启')
      startPolling(res.version || version)
    } catch (error) {
      setMessage('切换失败: ' + errorText(error))
      abandon()
    }
    setPerforming(null)
  }

  const installPackage = async (version: string, older: boolean) => {
    const verb = older ? '回滚' : '更新'
    begin(version, 'downloading', version, older ? '正在发起版本回滚...' : '正在发起应用包更新...', 'app-package')
    startPolling(version)
    try {
      const res = await api.performUpdate(version, 'app-package')
      if (res.ok === false) throw new Error(res.error || `${verb}失败`)
      setMessage(res.message || `${verb}已触发`)
      dismissUpdate(version)
    } catch (error) {
      setMessage(`${verb}失败: ` + errorText(error))
      if (requestFailed(error)) abandon()
    }
    setPerforming(null)
  }

  const installImage = async (key: string, imageVersion: string) => {
    begin(key, 'installing', imageVersion, '正在发起完整镜像更新...', 'docker-image')
    startPolling(imageVersion)
    try {
      const res = await api.performUpdate(imageVersion, 'docker-image')
      if (res.ok === false) throw new Error(res.error || '完整镜像更新失败')
      setMessage(res.message || '完整镜像更新已触发')
      dismissUpdate(imageVersion)
    } catch (error) {
      if (!requestFailed(error)) {
        setMessage('完整镜像更新已触发，服务可能正在重启')
      } else {
        // 缺少 Docker 条件时不重复报错，下方会显示处理办法。
        const text = errorText(error)
        setMessage(isDockerSetupError(text) ? text : '完整镜像更新失败: ' + text)
        abandon()
      }
    }
    setPerforming(null)
  }

  const installed: InstalledVersion | null = result ?? local
  return {
    checking, result, installed, performing, message, progress,
    switchTo: switchTarget(rollbackVersion, installed),
    check, rollback, installPackage, installImage,
  }
}

export type Updates = ReturnType<typeof useUpdates>
