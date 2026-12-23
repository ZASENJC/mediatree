import { useEffect, useState } from 'react'
import { api } from '../../sdk/api'
import { errorText } from '../../sdk/api/errors'
import { platformApi } from '../../sdk/api/platform'
import { btnPrimary, cardClass, inputClass, labelClass, messageClass, sectionTitle } from './settingsUi'
import { useRestore } from './useRestore'

/** Python 后端的备份范围；新后端自己说明。 */
const DEFAULT_NOTE = '完整备份包含数据库 + 所有封面图片缓存。备份不含设置（账号、刮削令牌等）和上传的字体，需要时请另外保存。'

export function BackupPanel() {
  const [note, setNote] = useState(DEFAULT_NOTE)
  const [busy, setBusy] = useState<'core' | 'full' | 'restore' | null>(null)
  const [message, setMessage] = useState('')
  const { restore: runRestore, waiting, reloadButton } = useRestore()
  const disabled = busy !== null || waiting

  useEffect(() => {
    platformApi.backups().then(stored => stored.note && setNote(stored.note)).catch(() => {})
  }, [])

  const download = async (type: 'core' | 'full') => {
    setBusy(type)
    setMessage(type === 'full' ? '正在准备完整备份，封面较多时需要等一会儿…' : '')
    try {
      await api.downloadBackup(type)
      setMessage('备份已开始下载')
    } catch (error) {
      setMessage(`下载失败：${errorText(error)}`)
    }
    setBusy(null)
  }

  const restore = async (file?: File) => {
    if (!file) return
    if (!confirm('确定要恢复备份 "' + file.name + '"？当前数据将被覆盖。')) return
    setBusy('restore')
    setMessage('正在恢复，请不要关闭页面…')
    try {
      setMessage(await runRestore(() => api.restoreBackupFile(file)))
    } catch (error) {
      setMessage(`恢复失败：${errorText(error)}`)
    }
    setBusy(null)
  }

  return (
    <div className={cardClass}>
      <h2 className={sectionTitle}>数据备份与恢复</h2>
      <div className="settings-backup-actions">
        <button type="button" onClick={() => download('core')} disabled={disabled} className={btnPrimary}>
          {busy === 'core' ? '准备中...' : '下载数据库备份'}
        </button>
        <button type="button" onClick={() => download('full')} disabled={disabled} className={btnPrimary}>
          {busy === 'full' ? '准备中...' : '下载完整备份 (含封面图)'}
        </button>
      </div>
      <p className="mt-3 text-xs text-gray-500">备份文件可通过下方上传恢复。{note}</p>
      <div className="mt-3">
        <label className={labelClass} htmlFor="settings-restore-file">上传备份恢复</label>
        <div className="settings-file-field flex min-w-0 items-center gap-2">
          <input
            id="settings-restore-file"
            type="file"
            accept=".db,.tar.gz,.gz"
            disabled={disabled}
            onChange={e => {
              const file = e.target.files?.[0]
              e.currentTarget.value = ''
              void restore(file)
            }}
            className={inputClass + " settings-file-input"}
          />
        </div>
      </div>
      {message && <p className={"mt-3 " + messageClass(message)} role="status">{message}</p>}
      {reloadButton}
    </div>
  )
}
