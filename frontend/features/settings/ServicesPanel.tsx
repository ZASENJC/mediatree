import { useEffect, useState } from 'react'
import { errorText } from '../../sdk/api/errors'
import { platformApi, type ServiceModule } from '../../sdk/api/platform'
import { onLiveEvent } from '../../sdk/live'
import { moduleInfo } from '../../sdk/moduleInfo'
import { btnDark, cardClass, ErrorNote, sectionTitle } from './settingsUi'

type Action = 'enable' | 'disable' | 'restart'

const REFRESH_MS = 10_000

/** `stopped` 是用户主动停用；`disabled` 是反复失败后自动停下，等人处理。 */
function describeState(module: ServiceModule): { label: string; tone: string } {
  switch (module.state) {
    case 'ready': return module.healthy ? { label: '正常', tone: 'text-apple-mint' } : { label: '响应异常', tone: 'text-apple-yellow' }
    case 'starting': return { label: '启动中', tone: 'text-apple-yellow' }
    case 'degraded': return { label: '部分功能受限', tone: 'text-apple-yellow' }
    case 'draining': return { label: '正在停止', tone: 'text-apple-yellow' }
    case 'stopped': return { label: '已停用', tone: 'text-gray-400' }
    case 'crashloop': return { label: '反复出错，正在重试', tone: 'text-red-400' }
    case 'disabled': return { label: '反复出错，已停下', tone: 'text-red-400' }
    default: return { label: '未运行', tone: 'text-red-400' }
  }
}

const needsAttention = (module: ServiceModule) =>
  module.state !== 'stopped' && !(module.state === 'ready' && module.healthy)

function ServiceRow({ module, busy, onAction }: {
  module: ServiceModule
  busy: boolean
  onAction: (action: Action) => void
}) {
  const { label, description } = moduleInfo(module.id)
  const state = describeState(module)
  const halted = module.state === 'stopped' || module.state === 'disabled'
  const isCore = module.kind === 'core-service'
  return (
    <li className="rounded-2xl bg-white/[0.06] p-3" data-service={module.id}>
      <div className="flex flex-wrap items-center gap-2">
        <div className="min-w-0 flex-1 basis-40">
          <p className="text-sm font-medium text-white">
            {label}
            <span className={`ml-2 text-xs font-normal ${state.tone}`}>{state.label}</span>
          </p>
          {description && <p className="mt-0.5 text-xs text-gray-500">{description}</p>}
        </div>
        {halted ? (
          <button type="button" disabled={busy} onClick={() => onAction('enable')} className={btnDark}>启用</button>
        ) : (
          <>
            <button type="button" disabled={busy} onClick={() => onAction('restart')} className={btnDark}>重启</button>
            {!isCore && (
              <button type="button" disabled={busy} onClick={() => onAction('disable')} className={btnDark}>停用</button>
            )}
          </>
        )}
      </div>
      {module.last_error && needsAttention(module) && (
        <p className="mt-1.5 break-words text-xs text-red-400">{module.last_error}</p>
      )}
    </li>
  )
}

export function ServicesPanel({ initial }: { initial: ServiceModule[] }) {
  const [modules, setModules] = useState(initial)
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState('')

  const refresh = () => platformApi.modules().then(next => {
    setModules(next)
    setError('')
  }, reason => setError(errorText(reason)))

  useEffect(() => {
    void refresh()
    const timer = window.setInterval(refresh, REFRESH_MS)
    const stop = onLiveEvent('module.state_changed', () => void refresh())
    return () => {
      window.clearInterval(timer)
      stop()
    }
  }, [])

  const control = async (module: ServiceModule, action: Action) => {
    const { label } = moduleInfo(module.id)
    if (action === 'disable' && !confirm(`停用“${label}”后，相关功能会暂时不能用。确定停用？`)) return
    setBusy(module.id)
    try {
      await platformApi.controlModule(module.id, action)
      await refresh()
    } catch (reason) {
      setError(errorText(reason))
    }
    setBusy(null)
  }

  const troubled = modules.filter(needsAttention)
  return (
    <div className={cardClass}>
      <h2 className={sectionTitle}>服务状态</h2>
      <p className="mb-3 text-xs text-gray-500">
        {troubled.length === 0 ? '所有服务运行正常。' : `有 ${troubled.length} 项服务需要留意，其余功能不受影响。`}
      </p>
      {error && <div className="mb-3"><ErrorNote>{error}</ErrorNote></div>}
      <ul className="space-y-2">
        {modules.map(module => (
          <ServiceRow key={module.id} module={module} busy={busy === module.id} onAction={action => control(module, action)} />
        ))}
      </ul>
    </div>
  )
}
