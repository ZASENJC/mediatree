const RELOADED_AT = 'mediatree:shell:chunk_reloaded_at'

/** 服务器更新后，旧页面引用的脚本已不存在：确认首页换了入口脚本，再刷新一次拿到新版本。 */
export async function reloadIfUpdated(): Promise<void> {
  try {
    const entry = document.querySelector('script[type=module][src]')?.getAttribute('src')
    const res = await fetch('/', { cache: 'no-store' })
    if (!entry || !res.ok || (await res.text()).includes(entry)) return
    // 限制频率，避免一直刷新。
    if (Date.now() - Number(sessionStorage.getItem(RELOADED_AT)) < 60_000) return
    sessionStorage.setItem(RELOADED_AT, String(Date.now()))
    window.location.reload()
  } catch {
    // 连不上服务器时不刷新，页面上会有错误提示。
  }
}
