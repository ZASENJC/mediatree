import { useState } from 'react'
import { api, setToken } from '../../sdk/api'
import { ApiError, errorText } from '../../sdk/api/errors'
import { renewingSession } from '../../sdk/api/session'
import { useRetryCountdown } from '../../sdk/useRetryCountdown'
import { btnPrimary, cardClass, inputClass, labelClass, messageClass, sectionTitle } from './settingsUi'

const EMPTY = { oldUser: '', oldPass: '', newUser: '', newPass: '' }

const FIELDS: Array<{ key: keyof typeof EMPTY; label: string; type: string; autoComplete: string }> = [
  { key: 'oldUser', label: '当前用户名', type: 'text', autoComplete: 'username' },
  { key: 'oldPass', label: '当前密码', type: 'password', autoComplete: 'current-password' },
  { key: 'newUser', label: '新用户名', type: 'text', autoComplete: 'off' },
  { key: 'newPass', label: '新密码', type: 'password', autoComplete: 'new-password' },
]

/** 会话由密码签发，改密后旧会话立即失效，所以用新密码换一个。 */
async function renewSession(user: string, password: string): Promise<string> {
  try {
    setToken((await api.login(user, password)).token)
    await api.ensureMediaToken(true).catch(() => {})
    return '密码已更新'
  } catch {
    return '密码已更新，请用新密码重新登录'
  }
}

export function AccountPanel() {
  const [form, setForm] = useState(EMPTY)
  const [message, setMessage] = useState('')
  const [saving, setSaving] = useState(false)
  const [waitSeconds, startWaiting] = useRetryCountdown(() => setMessage(''))

  const submit = async (event: React.FormEvent) => {
    event.preventDefault()
    if (waitSeconds > 0) return
    setSaving(true)
    setMessage('')
    try {
      setMessage(await renewingSession(async () => {
        await api.changePassword(form.oldUser, form.oldPass, form.newUser, form.newPass)
        return renewSession(form.newUser.trim(), form.newPass)
      }))
      setForm(EMPTY)
    } catch (error) {
      const wrongPassword = error instanceof ApiError && error.status === 401
      setMessage(`更新失败：${wrongPassword ? '当前用户名或密码不正确' : errorText(error)}`)
      if (error instanceof ApiError && error.status === 429) startWaiting(error.retryAfter)
    }
    setSaving(false)
  }

  return (
    <div className={cardClass}>
      <h2 className={sectionTitle}>账号安全</h2>
      <form onSubmit={submit} className="space-y-3">
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          {FIELDS.map(({ key, label, type, autoComplete }) => (
            <label key={key} className="block">
              <span className={labelClass}>{label}</span>
              <input
                type={type}
                value={form[key]}
                autoComplete={autoComplete}
                onChange={e => setForm(prev => ({ ...prev, [key]: e.target.value }))}
                className={inputClass}
              />
            </label>
          ))}
        </div>
        {message && <p className={messageClass(message)} role="status">{message}</p>}
        <button type="submit" disabled={saving || waitSeconds > 0} className={btnPrimary}>
          {waitSeconds > 0 ? `请等待 ${waitSeconds} 秒` : saving ? '更新中...' : '修改用户名/密码'}
        </button>
      </form>
    </div>
  )
}
