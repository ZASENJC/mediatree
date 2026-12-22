import { useState, useEffect } from 'react'
import { api, setToken, getToken, getServerUrl, setServerUrl, isNativeApp } from '../../sdk/api'
import { ApiError, errorText } from '../../sdk/api/errors'

function loginErrorText(error: unknown, setupMode: boolean): string {
  if (error instanceof ApiError) {
    if (error.status === 401) return '账号或密码错误'
    if (error.status === 409) return '管理员账号状态已变化，请刷新页面后重试'
    if (error.status === 429 && !/[\u4e00-\u9fff]/.test(error.message)) return '尝试次数过多，请稍后再试'
  }
  return errorText(error, setupMode ? '初始化失败' : '登录失败，请稍后再试')
}

function AdminLostHelp({ detail, onBack }: { detail: string; onBack: () => void }) {
  return (
    <div className="glass-modal space-y-3 p-6" role="alert">
      <h2 className="text-lg font-semibold text-apple-yellow">管理员账号信息丢失</h2>
      <p className="text-sm text-gray-300">{detail}</p>
      <p className="text-sm text-gray-400">为了防止别人抢先创建账号，网页上不能重新初始化。请在运行 MediaTree 的机器上选一种办法：</p>
      <ol className="list-decimal space-y-2 pl-5 text-sm text-gray-300">
        <li>从备份恢复数据目录里的 <code className="text-white">config.json</code>，然后重启。</li>
        <li>
          执行下面的命令重置管理员，媒体库和播放记录不受影响：
          <code className="mt-1 block select-all break-all rounded-xl bg-black/30 px-3 py-2 text-xs text-white">docker exec 容器名 mt-host reset-admin</code>
        </li>
      </ol>
      <button type="button" onClick={onBack} className="glass-button w-full py-2 text-sm">已处理，重新检查</button>
    </div>
  )
}

export default function Login({ onLogin }: { onLogin?: () => void }) {
  const nativeApp = isNativeApp()
  const [serverUrlInput, setServerUrlInput] = useState(() => getServerUrl())
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)
  const [adminLost, setAdminLost] = useState('')
  const [waitSeconds, setWaitSeconds] = useState(0)
  const [needAuth, setNeedAuth] = useState(true)
  const [authConfigured, setAuthConfigured] = useState(true)
  const [checking, setChecking] = useState(true)
  const [loggedOut, setLoggedOut] = useState(
    () => new URLSearchParams(window.location.search).has('logout')
  )
  const setupMode = needAuth && !authConfigured

  useEffect(() => {
    if (nativeApp && !getServerUrl()) {
      setChecking(false)
      return
    }
    api.authStatus().then(data => {
      setNeedAuth(data.need_auth)
      setAuthConfigured(data.auth_configured)
      if (!data.need_auth) {
        if (!loggedOut) {
          onLogin?.()
          window.location.href = '/'
          return
        }
        setChecking(false)
        return
      }
      const tok = getToken()
      if (tok && data.auth_configured) {
        window.location.href = '/'
        return
      }
      setChecking(false)
    }).catch(() => setChecking(false))
  }, [nativeApp])

  useEffect(() => {
    if (waitSeconds <= 0) return
    const timer = window.setTimeout(() => setWaitSeconds(seconds => seconds - 1), 1000)
    return () => window.clearTimeout(timer)
  }, [waitSeconds])

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (waitSeconds > 0) return
    if (nativeApp) {
      const normalized = setServerUrl(serverUrlInput)
      setServerUrlInput(normalized)
      if (!normalized) {
        setError('请输入服务器地址')
        return
      }
    }
    if (!nativeApp && (!username || !password)) return
    setLoading(true)
    setError('')
    try {
      const status = await api.authStatus()
      setNeedAuth(status.need_auth)
      setAuthConfigured(status.auth_configured)
      if (!status.need_auth) {
        onLogin?.()
        window.location.href = '/'
        return
      }
      if (!username || !password) {
        setError('请输入账号和密码')
        setLoading(false)
        return
      }
      if (!status.auth_configured && password.length < 8) {
        setError('密码至少需要 8 位')
        setLoading(false)
        return
      }
      const data = status.auth_configured
        ? await api.login(username, password)
        : await api.setupAuth(username, password)
      if (data.ok) {
        setToken(data.token || '')
        await api.ensureMediaToken(true).catch(() => {})
        onLogin?.()
        window.location.href = '/'
      }
    } catch (err) {
      if (err instanceof ApiError && err.code === 'admin_lost') setAdminLost(err.message)
      else setError(loginErrorText(err, setupMode))
      if (err instanceof ApiError && err.status === 429) setWaitSeconds(err.retryAfter)
    }
    setLoading(false)
  }

  if (checking) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-aurora">
        <div className="animate-pulse text-lg text-gray-400">检查中...</div>
      </div>
    )
  }

  if (!needAuth && !loggedOut) return null

  return (
    <div className="flex min-h-screen items-center justify-center bg-aurora px-4 py-10">
      <div className="w-full max-w-sm">
        <div className="mb-8 text-center">
          <img
            src="/login-logo.png"
            alt="MediaTree"
            className="mx-auto mb-4 h-16 w-16 object-contain drop-shadow-[0_0_18px_rgba(190,255,170,0.45)]"
          />
          <h1 className="text-4xl font-bold tracking-tight text-white">MediaTree</h1>
          <p className="mt-2 text-sm text-gray-500">{setupMode ? '创建管理员账号后开始使用' : '登录以访问媒体库'}</p>
        </div>

        {adminLost ? (
          <AdminLostHelp detail={adminLost} onBack={() => window.location.reload()} />
        ) : (
        <form onSubmit={handleSubmit} className="glass-modal space-y-4 p-6">
          {nativeApp && (
            <div>
              <label className="mb-1.5 block text-sm text-gray-400">服务器地址</label>
              <input
                type="text"
                value={serverUrlInput}
                onChange={e => setServerUrlInput(e.target.value)}
                placeholder="http://192.168.1.10:27580"
                autoCapitalize="none"
                autoCorrect="off"
                className="glass-input w-full px-3 py-2.5 text-sm"
              />
              <p className="mt-1.5 text-xs text-gray-500">填写正在运行的 MediaTree 后端地址。</p>
            </div>
          )}
          <div>
            <label className="mb-1.5 block text-sm text-gray-400">{setupMode ? '管理员账号' : '账号'}</label>
            <input
              type="text"
              value={username}
              onChange={e => setUsername(e.target.value)}
              placeholder={setupMode ? '创建管理员账号' : '输入账号'}
              autoFocus
              className="glass-input w-full px-3 py-2.5 text-sm"
            />
          </div>
          <div>
            <label className="mb-1.5 block text-sm text-gray-400">{setupMode ? '管理员密码' : '密码'}</label>
            <input
              type="password"
              value={password}
              onChange={e => setPassword(e.target.value)}
              placeholder={setupMode ? '至少 8 位密码' : '输入密码'}
              className="glass-input w-full px-3 py-2.5 text-sm"
            />
          </div>
          {error && (
            <p role="alert" className="text-sm text-red-400">{error}</p>
          )}
          <button
            type="submit"
            disabled={loading || waitSeconds > 0}
            className="glass-button-primary w-full py-2.5 text-sm"
          >
            {waitSeconds > 0 ? `请等待 ${waitSeconds} 秒` : loading ? '连接中...' : (setupMode ? '创建并进入' : (nativeApp ? '连接 / 登录' : '登录'))}
          </button>
        </form>
        )}
      </div>
    </div>
  )
}
