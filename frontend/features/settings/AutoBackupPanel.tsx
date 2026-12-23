import { useCallback, useEffect, useRef, useState } from 'react'
import { taskError } from '../../components/TaskList'
import { errorText } from '../../sdk/api/errors'
import { platformApi, type BackupFile, type BackupSchedule } from '../../sdk/api/platform'
import { isActiveTask, upsertTask } from '../../sdk/tasks'
import { formatBytes, formatTime } from '../../sdk/time'
import { useTasks } from '../../sdk/useTasks'
import { btnDark, cardClass, messageClass, OptionRow, sectionTitle, Switch } from './settingsUi'
import { useRestore } from './useRestore'

const INTERVALS = [6, 12, 24, 72, 168]
const KEEPS = [3, 5, 7, 14, 30]

const intervalLabel = (hours: number) =>
  hours % 168 === 0 ? `每 ${hours / 168} 周` : hours % 24 === 0 ? `每 ${hours / 24} 天` : `每 ${hours} 小时`

/** 服务器上的值可能不在预设里，补进去，避免下拉框显示成别的值。 */
const withCurrent = (options: number[], current: number) =>
  options.includes(current) ? options : [...options, current].sort((a, b) => a - b)

function Choice({ label, value, options, render, disabled, onChange }: {
  label: string
  value: number
  options: number[]
  render: (value: number) => string
  disabled: boolean
  onChange: (value: number) => void
}) {
  return (
    <select
      aria-label={label}
      value={value}
      disabled={disabled}
      onChange={e => onChange(Number(e.target.value))}
      className="glass-input px-2 py-1.5 text-xs text-gray-300"
    >
      {withCurrent(options, value).map(option => (
        <option key={option} value={option}>{render(option)}</option>
      ))}
    </select>
  )
}

function BackupRow({ file, disabled, onRestore, onDelete }: {
  file: BackupFile
  disabled: boolean
  onRestore: () => void
  onDelete: () => void
}) {
  return (
    <li className="flex flex-wrap items-center gap-2 rounded-2xl bg-white/[0.06] p-3">
      <div className="min-w-0 flex-1 basis-40">
        <p className="text-sm font-medium text-white">{formatTime(file.created_at, file.name)}</p>
        <p className="mt-0.5 truncate text-xs text-gray-500" title={file.name}>{formatBytes(file.size)} · {file.name}</p>
      </div>
      <button type="button" onClick={onRestore} disabled={disabled} className={btnDark}>恢复</button>
      <button type="button" onClick={onDelete} disabled={disabled} className={btnDark}>删除</button>
    </li>
  )
}

/** 旧后端没有这组接口，此时整块不显示。 */
export function AutoBackupPanel() {
  const [schedule, setSchedule] = useState<BackupSchedule | null>(null)
  const [files, setFiles] = useState<BackupFile[]>([])
  const [note, setNote] = useState('')
  const [working, setWorking] = useState(false)
  const { restore: runRestore, waiting, reloadButton } = useRestore()
  const busy = working || waiting
  const latest = useTasks().tasks.find(task => task.kind === 'backup')
  const backingUp = Boolean(latest && isActiveTask(latest))
  const wasBackingUp = useRef(false)
  const [message, setMessage] = useState('')

  const reload = useCallback(async () => {
    const [nextSchedule, stored] = await Promise.all([platformApi.backupSchedule(), platformApi.backups()])
    setSchedule(nextSchedule)
    setFiles(stored.backups)
    setNote(stored.note || '')
  }, [])

  useEffect(() => { reload().catch(() => {}) }, [reload])

  useEffect(() => {
    if (wasBackingUp.current && latest && !backingUp) {
      setMessage(latest.state === 'done' ? '备份完成' : `备份失败：${taskError(latest) || '任务没有完成'}`)
      reload().catch(() => {})
    }
    wasBackingUp.current = backingUp
  }, [backingUp, latest, reload])

  const run = async (action: () => Promise<string>, failure: string) => {
    setWorking(true)
    setMessage('')
    try {
      setMessage(await action())
    } catch (error) {
      setMessage(`${failure}：${errorText(error)}`)
    }
    setWorking(false)
  }

  if (!schedule) return null

  const save = (change: Partial<BackupSchedule>) => run(async () => {
    const { enabled, interval_hours, keep } = { ...schedule, ...change }
    setSchedule(await platformApi.saveBackupSchedule({ enabled, interval_hours, keep }))
    return '已保存'
  }, '保存失败')

  const restore = (file: BackupFile) => {
    if (!confirm(`确定要恢复到 ${formatTime(file.created_at, file.name)} 的备份？当前数据将被覆盖。`)) return
    void run(() => runRestore(() => platformApi.restoreBackup(file.name)), '恢复失败')
  }

  const backUpNow = () => run(async () => {
    upsertTask(await platformApi.startBackup())
    return '正在备份，可以离开此页面'
  }, '备份失败')

  const remove = (file: BackupFile) => {
    if (!confirm(`确定删除 ${formatTime(file.created_at, file.name)} 的备份？`)) return
    void run(async () => {
      await platformApi.deleteBackup(file.name)
      setFiles(prev => prev.filter(item => item.name !== file.name))
      return '备份已删除'
    }, '删除失败')
  }

  return (
    <div className={cardClass}>
      <h2 className={sectionTitle}>自动备份</h2>
      <div className="settings-option-group">
        <OptionRow title="定时备份数据库" description="自动保存媒体库、播放进度和收藏，不包含封面图。">
          <Switch checked={schedule.enabled} label="定时备份数据库" disabled={busy} onToggle={() => save({ enabled: !schedule.enabled })} />
        </OptionRow>
        <OptionRow title="备份频率" description={schedule.enabled ? `下次备份：${formatTime(schedule.next_run)}` : '开启后按此频率备份。'}>
          <Choice label="备份频率" value={schedule.interval_hours} options={INTERVALS} render={intervalLabel} disabled={busy} onChange={interval_hours => save({ interval_hours })} />
        </OptionRow>
        <OptionRow title="保留份数" description="超出后删除最早的自动备份，手动备份不会被清理。">
          <Choice label="保留份数" value={schedule.keep} options={KEEPS} render={keep => `${keep} 份`} disabled={busy} onChange={keep => save({ keep })} />
        </OptionRow>
      </div>
      <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
        <p className="text-xs text-gray-500">上次自动备份：{formatTime(schedule.last_run, '还没有备份过')}</p>
        <button type="button" onClick={backUpNow} disabled={busy || backingUp} className={btnDark}>
          {backingUp ? '正在备份...' : '立即备份'}
        </button>
      </div>
      {note && <p className="mt-2 text-xs leading-relaxed text-gray-500">{note}</p>}
      {schedule.last_error && <p className="mt-1 break-words text-xs text-red-400">上次自动备份失败：{schedule.last_error}</p>}
      {files.length > 0 && (
        <ul className="mt-3 space-y-2" aria-label="服务器上的备份">
          {files.map(file => (
            <BackupRow key={file.name} file={file} disabled={busy} onRestore={() => restore(file)} onDelete={() => remove(file)} />
          ))}
        </ul>
      )}
      {message && <p className={"mt-3 " + messageClass(message)} role="status">{message}</p>}
      {reloadButton}
    </div>
  )
}
