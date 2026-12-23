import { expect, test, type Page, type Route } from '@playwright/test'
import { findMovie, openSettings } from './helpers'

/**
 * 新接口的响应在浏览器里替换掉，因此对旧后端也能验证界面。
 * 这里的字段就是前端依赖的形状。
 */
const json = (route: Route, body: unknown, status = 200, headers: Record<string, string> = {}) =>
  route.fulfill({ status, contentType: 'application/json', headers, body: JSON.stringify(body) })

const now = Date.now()
const scanTask = {
  id: '01JFB0000000000000000000A1', kind: 'scan', scope: '/media/Anime', trigger: 'manual', state: 'running',
  cancel_requested: false, progress: { done: 12, total: 40, failed: 1 }, created_at: now, finished_at: null,
}
const backupTask = {
  id: '01JFA0000000000000000000A1', kind: 'backup', scope: null, trigger: 'schedule', state: 'failed',
  progress: null, error: '磁盘空间不足', created_at: now - 60_000, finished_at: now - 50_000,
}

async function mockTasks(page: Page) {
  const state = { scan: { ...scanTask } as Record<string, unknown> }
  await page.route('**/api/tasks?*', route => json(route, { tasks: [state.scan, backupTask] }))
  await page.route('**/api/tasks/*/cancel', route => {
    state.scan = { ...state.scan, state: 'cancelled', finished_at: Date.now() }
    return json(route, state.scan)
  })
  await page.route('**/api/events', route => json(route, { detail: 'Not Found' }, 404))
  return state
}

async function mockBackups(page: Page) {
  const backups = [{ name: 'mediatree_auto_20261222_040000.db', size: 5_242_880, created_at: now }]
  const task = { ...backupTask, trigger: 'manual', error: null, scope: 'server', state: 'running', finished_at: null as number | null }
  const tasks: unknown[] = []
  await page.route('**/api/backup/schedule', route => json(route, {
    enabled: false, interval_hours: 24, keep: 7, last_run: null, last_error: null, next_run: null,
  }))
  await page.route('**/api/backups', route => {
    if (route.request().method() !== 'POST') return json(route, { backups })
    tasks.push(task)
    const started = { ...task }
    setTimeout(() => {
      Object.assign(task, { state: 'done', finished_at: Date.now() })
      backups.unshift({ name: 'mediatree_backup_20261222_120000.db', size: 5_300_000, created_at: Date.now() })
    }, 1000)
    return json(route, started)
  })
  return { tasks }
}

test('任务中心：顶栏提示、取消、设置页里的完整列表', async ({ page }) => {
  await mockTasks(page)
  await page.goto('/')
  await page.getByRole('button', { name: /任务中心，1 个任务进行中/ }).click()
  const panel = page.getByRole('dialog', { name: '任务中心' })
  await expect(panel.getByText('扫描 · Anime')).toBeVisible()
  await expect(panel.getByText(/12\/40/)).toBeVisible()
  await expect(panel.getByText('磁盘空间不足')).toBeVisible()
  await panel.getByRole('button', { name: '取消' }).click()
  await expect(panel.getByText('已取消')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(page.getByRole('button', { name: /任务中心，/ })).toHaveCount(0)

  await openSettings(page, '任务中心')
  await expect(page.getByRole('tabpanel').getByText('扫描 · Anime')).toBeVisible()
})

test('任务进度由事件流推送，断开后改为轮询', async ({ page }) => {
  const state = await mockTasks(page)
  await page.unroute('**/api/events')
  let connections = 0
  await page.route('**/api/events', route => {
    connections += 1
    const line = { type: 'task.updated', data: { ...scanTask, progress: { done: 30, total: 40 } } }
    // 响应发完即断开，等同于连接中断。
    return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: `\n${JSON.stringify(line)}\n` })
  })
  await page.goto('/')
  await page.getByRole('button', { name: /任务中心，1 个/ }).click()
  await expect.poll(() => connections).toBeGreaterThan(1)
  state.scan = { ...state.scan, progress: { done: 39, total: 40 } }
  await expect(page.getByText(/39\/40/)).toBeVisible()
})

test('服务状态：中文名称，核心服务不能停用，停用要确认', async ({ page }) => {
  const modules = [
    { id: 'catalog', kind: 'core-service', version: '1', generation: 1, state: 'ready', healthy: true, needs_operator: false, last_error: null },
    { id: 'metadata', kind: 'service', version: '1', generation: 1, state: 'ready', healthy: true, needs_operator: false, last_error: null },
    { id: 'subtitles', kind: 'service', version: '1', generation: 3, state: 'disabled', healthy: false, needs_operator: true, last_error: '进程启动后立即退出' },
  ]
  await page.route('**/api/modules', route => json(route, { modules }))
  await page.route('**/api/modules/metadata/disable', route => {
    modules[1] = { ...modules[1], state: 'stopped', healthy: false }
    return json(route, { ok: true, id: 'metadata', generation: 2 })
  })
  await page.goto('/')
  await openSettings(page, '服务状态')
  const row = (id: string) => page.locator(`[data-service="${id}"]`)
  await expect(row('catalog')).toContainText('媒体库浏览')
  await expect(row('catalog').getByRole('button', { name: '停用' })).toHaveCount(0)
  await expect(row('subtitles')).toContainText('反复出错，已停下')
  await expect(row('subtitles')).toContainText('进程启动后立即退出')

  page.once('dialog', dialog => dialog.accept())
  await row('metadata').getByRole('button', { name: '停用' }).click()
  await expect(row('metadata')).toContainText('已停用')
  await expect(row('metadata').getByRole('button', { name: '启用' })).toBeVisible()
})

test('服务暂停时说明原因，恢复后自动刷新', async ({ page }) => {
  let down = true
  await page.route('**/api/folders*', route => down
    ? json(route, { detail: '模块暂不可用', code: 'module_unavailable', module: 'catalog' }, 503)
    : route.continue())
  await page.goto('/')
  await expect(page.getByText('“媒体库浏览”服务暂时不可用，请稍后再试')).toBeVisible()
  down = false
  await expect(page.locator('.home-poster-card').first()).toBeVisible({ timeout: 60_000 })
})

test('播放进度存不上时暂存本机，恢复后补传', async ({ page }) => {
  let down = true
  const saved: unknown[] = []
  await page.route('**/api/progress/*', route => {
    if (route.request().method() !== 'POST') return json(route, { position: 0, played: false, progress_percent: 0 })
    if (down) return json(route, { detail: '存储服务暂不可用', code: 'storage_unavailable' }, 503)
    saved.push(route.request().postDataJSON())
    return json(route, { ok: true, played: false, progress_percent: 50 })
  })
  await page.goto('/')
  const movie = await findMovie(page, 'ABP123.mp4')
  await page.goto(`/detail/${movie.id}`)
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  await page.waitForTimeout(700)
  await page.getByRole('button', { name: '返回' }).click()
  await expect.poll(() => page.evaluate(() => localStorage.getItem('mediatree:player:progress_outbox'))).toContain(`"movie_id":${movie.id}`)

  down = false
  await page.evaluate(() => window.dispatchEvent(new Event('online')))
  await expect.poll(() => saved.length).toBe(1)
  await expect.poll(() => page.evaluate(() => localStorage.getItem('mediatree:player:progress_outbox'))).toBeNull()
})

test('健康检查：从设置进入，分类显示，点击跳到影片或文件夹', async ({ page }) => {
  await page.goto('/')
  const movie = await findMovie(page, 'Movie [tmdbid=603].mkv')
  const item = { id: movie.id, title: '黑客帝国', code: movie.code, path: 'Movie [tmdbid=603].mkv' }
  const sized = { ...item, size: 1_500_000_000 }
  await page.route('**/api/library/health?*', route => json(route, {
    media_root: movie.media_root,
    counts: { duplicates: 1, missing_episodes: 1, unscraped: 250, missing_cover: 0, pending_review: 0 },
    duplicates: [{ key: 'tmdb:movie:603', title: '黑客帝国', movies: [sized, { ...sized, id: movie.id + 1, path: '备份/黑客帝国.mkv', size: null }] }],
    missing_episodes: [{ folder: '葬送的芙莉莲', title: '葬送的芙莉莲', season: 1, present: [1, 2, 6, 8], missing: [3, 4, 5, 7] }],
    unscraped: [item], missing_cover: [], pending_review: [],
  }))
  await openSettings(page, '媒体库')
  await page.locator('.settings-library-card', { hasText: 'Anime' }).getByRole('button', { name: '健康检查' }).click()
  await expect(page.getByRole('heading', { name: '媒体库健康检查' })).toBeVisible()
  await expect(page.getByRole('dialog', { name: '设置' })).toHaveCount(0)
  await expect(page.getByText('2 个文件')).toBeVisible()

  await page.getByRole('tab', { name: /未刮削/ }).click()
  await expect(page.getByText('共 250 项，这里显示前 1 项')).toBeVisible()
  await page.getByRole('tab', { name: /疑似缺集/ }).click()
  await page.getByText('可能缺第 3–5、7 集').click()
  await expect(page).toHaveURL(/\/folder\?/)
  await page.goBack()
  await page.getByRole('tab', { name: /重复影片/ }).click()
  await page.getByRole('link', { name: /黑客帝国/ }).first().click()
  await expect(page).toHaveURL(new RegExp(`/detail/${movie.id}$`))
})

test('自动备份：修改设置、删除备份', async ({ page }) => {
  let schedule = { enabled: false, interval_hours: 24, keep: 7, last_run: null as number | null, last_error: null as string | null, next_run: null as number | null }
  let backups = [
    { name: 'mediatree-20261222-040000.db', size: 5_242_880, created_at: now },
    { name: 'mediatree-20261221-040000.db', size: 5_000_000, created_at: now - 86_400_000 },
  ]
  await page.route('**/api/backup/schedule', route => {
    if (route.request().method() === 'POST') schedule = { ...schedule, ...route.request().postDataJSON(), next_run: now + 3_600_000 }
    return json(route, schedule)
  })
  await page.route('**/api/backups', route => json(route, { backups }))
  await page.route('**/api/backups/*', route => {
    backups = backups.filter(item => !route.request().url().includes(item.name))
    return json(route, { ok: true })
  })
  await page.goto('/')
  await openSettings(page, '数据与更新')
  const toggle = page.getByRole('switch', { name: '定时备份数据库' })
  await expect(toggle).toHaveAttribute('aria-checked', 'false')
  await toggle.click()
  await expect(toggle).toHaveAttribute('aria-checked', 'true')
  await page.getByLabel('保留份数').selectOption('14')
  await expect.poll(() => schedule).toMatchObject({ enabled: true, interval_hours: 24, keep: 14 })

  const list = page.getByRole('list', { name: '服务器上的备份' }).getByRole('listitem')
  await expect(list).toHaveCount(2)
  page.once('dialog', dialog => dialog.accept())
  await list.first().getByRole('button', { name: '删除' }).click()
  await expect(list).toHaveCount(1)
})

test('立即备份：完成后列表里出现新文件', async ({ page }) => {
  const { tasks } = await mockBackups(page)
  await page.route('**/api/tasks?*', route => json(route, { tasks }))
  await page.route('**/api/events', route => json(route, { detail: 'Not Found' }, 404))
  await page.goto('/')
  await openSettings(page, '数据与更新')
  await page.getByRole('button', { name: '立即备份' }).click()
  await expect(page.getByText('备份完成')).toBeVisible()
  await expect(page.getByRole('list', { name: '服务器上的备份' }).getByRole('listitem')).toHaveCount(2)
})

test('恢复后有孤立记录时先说明，再由用户刷新', async ({ page }) => {
  await mockBackups(page)
  await page.route('**/api/backups/*/restore', route => json(route, { ok: true, message: 'Backup restored successfully', orphan_count: 4 }))
  await page.goto('/')
  await openSettings(page, '数据与更新')
  await expect(page.getByText('备份不含设置')).toBeVisible()
  page.once('dialog', dialog => dialog.accept())
  await page.getByRole('list', { name: '服务器上的备份' }).getByRole('button', { name: '恢复' }).click()
  await expect(page.getByText('4 条标签、观看记录或分类找不到对应的影片')).toBeVisible()
  await expect(page.getByRole('button', { name: '立即备份' })).toBeDisabled()
  await Promise.all([page.waitForEvent('load'), page.getByRole('button', { name: '知道了，刷新页面' }).click()])
})

test('上传恢复后有说明时照原文显示，由用户刷新', async ({ page }) => {
  const notice = '原来的数据库已损坏，原文件留在数据目录的 damaged-1 文件夹里，占用 3.0 MB。它不会自动清理'
  await mockBackups(page)
  await page.route('**/api/restore/upload', route => json(route, { ok: true, message: 'Database restored successfully', orphan_count: 4, notice }))
  await page.goto('/')
  await openSettings(page, '数据与更新')
  page.once('dialog', dialog => dialog.accept())
  await page.getByLabel('上传备份恢复').setInputFiles({ name: 'old.db', mimeType: 'application/octet-stream', buffer: Buffer.from('x') })
  await expect(page.getByText(`恢复成功。${notice}。`, { exact: true })).toBeVisible()
  await expect(page.getByLabel('上传备份恢复')).toBeDisabled()
  await Promise.all([page.waitForEvent('load'), page.getByRole('button', { name: '知道了，刷新页面' }).click()])
})

test('别处恢复了数据库：提示并重新取当前页的数据', async ({ page }) => {
  await mockTasks(page)
  await page.unroute('**/api/events')
  let restored = false
  await page.route('**/api/events', route => {
    if (!restored) return new Promise(resolve => setTimeout(() => resolve(route.abort()), 500))
    const line = { type: 'database.restored', ts: now, data: {} }
    return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: `${JSON.stringify(line)}\n` })
  })
  await page.goto('/')
  await expect(page.locator('.home-poster-card').first()).toBeVisible()
  await page.route('**/api/folders*', route => json(route, { tree: [], total: 0 }))
  await page.route('**/api/movies?*', route => json(route, { movies: [], total: 0 }))
  restored = true
  await expect(page.getByText('数据库已恢复')).toBeVisible({ timeout: 60_000 })
  await expect(page.locator('.home-poster-card')).toHaveCount(0)
})

test('改密：限速时倒计时，成功后换用新会话，期间别的请求被拒绝也不退出登录', async ({ page }) => {
  let limited = true
  let renewed: unknown = null
  await page.route('**/api/auth/change-password', route => limited
    ? json(route, { detail: '尝试次数过多，请在 2 秒后重试。' }, 429, { 'Retry-After': '2' })
    : json(route, { ok: true }))
  await page.route('**/api/auth/login', async route => {
    await page.route('**/api/scan/status', other => json(other, { detail: 'Unauthorized' }, 401))
    await page.waitForResponse(response => response.url().endsWith('/api/scan/status') && response.status() === 401)
    await page.unroute('**/api/scan/status')
    renewed = route.request().postDataJSON()
    return json(route, { ok: true, token: await page.evaluate(() => localStorage.getItem('mediatree_token')) })
  })
  await page.goto('/')
  await openSettings(page, '账号安全')
  await page.getByLabel('当前用户名').fill('admin')
  await page.getByLabel('当前密码').fill('old-password')
  await page.getByLabel('新用户名').fill('admin')
  await page.getByLabel('新密码').fill('new-password')
  const submit = page.getByRole('button', { name: '修改用户名/密码' })
  await submit.click()
  await expect(page.getByText('更新失败：尝试次数过多，请在 2 秒后重试。')).toBeVisible()
  await expect(page.getByRole('button', { name: /请等待 \d 秒/ })).toBeDisabled()
  limited = false
  await submit.click()
  await expect(page.getByText('密码已更新')).toBeVisible()
  expect(renewed).toEqual({ username: 'admin', password: 'new-password' })
  await expect(page).not.toHaveURL(/login/)
})

test('接口说明了原因就显示原因，没说明时用固定文案', async ({ page }) => {
  await page.route('**/api/setup/status', route => json(route, { needs_setup: true, roots: ['/media/Anime'] }))
  let reply: { status: number; body: unknown } = { status: 400, body: { detail: 'TMDB 令牌格式不正确，设置没有保存' } }
  await page.route('**/api/setup/save', route => json(route, reply.body, reply.status))
  await page.goto('/')
  await page.getByRole('button', { name: '开始配置' }).click()
  const save = page.getByRole('button', { name: '完成配置' })
  await save.click()
  await expect(page.getByText('TMDB 令牌格式不正确，设置没有保存')).toBeVisible()
  reply = { status: 500, body: { detail: 'Internal Server Error' } }
  await save.click()
  await expect(page.getByText('保存失败', { exact: true })).toBeVisible()
  reply = { status: 503, body: {} }
  await save.click()
  await expect(page.getByText('服务正在启动或恢复数据，请稍后再试')).toBeVisible()
})

test('设置没读到时保存，不会清掉原来的 TMDB 令牌', async ({ page }) => {
  const saved: unknown[] = []
  await page.route('**/api/config', route => {
    if (route.request().method() === 'GET') return json(route, { detail: '配置暂时读不到' }, 500)
    saved.push(route.request().postDataJSON())
    return json(route, { ok: true })
  })
  await page.goto('/')
  await openSettings(page)
  await expect(page.getByText('读取设置失败：配置暂时读不到')).toBeVisible()
  await page.getByRole('button', { name: '保存全部' }).click()
  await expect(page.getByText('已保存', { exact: true })).toBeVisible()
  expect(saved).toEqual([])
})

test('支持拼音搜索的后端，搜索框里有提示', async ({ page }) => {
  await mockTasks(page)
  await page.goto('/')
  await page.getByRole('button', { name: '展开搜索' }).click()
  await expect(page.getByPlaceholder('搜索，支持拼音').first()).toBeVisible()
})

test.describe('登录提示', () => {
  test.use({ storageState: { cookies: [], origins: [] } })

  const submit = async (page: Page) => {
    await page.goto('/login')
    await page.getByPlaceholder('输入账号').fill('admin')
    await page.getByPlaceholder('输入密码').fill('whatever-1')
    await page.getByRole('button', { name: '登录' }).click()
  }

  test('尝试太多次时倒计时，到时间后提示消失', async ({ page }) => {
    await page.route('**/api/auth/login', route => json(route, { detail: '登录失败次数过多，请在 3 秒后重试。', code: 'too_many_attempts' }, 429, { 'Retry-After': '3' }))
    await submit(page)
    await expect(page.getByRole('alert')).toHaveText('登录失败次数过多，请在 3 秒后重试。')
    await expect(page.getByRole('button', { name: /请等待 \d 秒/ })).toBeDisabled()
    await expect(page.getByRole('button', { name: '登录' })).toBeEnabled()
    await expect(page.getByRole('alert')).toHaveCount(0)
  })

  test('连不上服务器时一打开就说明', async ({ page }) => {
    await page.route('**/api/auth/status', route => route.abort())
    await page.goto('/login')
    await expect(page.getByRole('alert')).toHaveText('无法连接服务器，请检查网络后重试')
  })

  test('配置无法读取时显示服务器给出的原因', async ({ page }) => {
    const detail = '配置文件 config.json 无法读取，已锁定登录与初始化。请在服务器上从备份恢复该文件后重启。'
    await page.route('**/api/auth/login', route => json(route, { detail }, 503))
    await submit(page)
    await expect(page.getByRole('alert')).toHaveText(detail)
  })

  test('管理员信息丢失时给出恢复办法', async ({ page }) => {
    await page.route('**/api/auth/login', route => json(route, { detail: '管理员账号丢失，已停止初始化', code: 'admin_lost' }, 503))
    await submit(page)
    await expect(page.getByRole('heading', { name: '管理员账号信息丢失' })).toBeVisible()
    await expect(page.getByText('mt-host reset-admin')).toBeVisible()
  })
})

test.describe('手机宽度', () => {
  test.use({ viewport: { width: 360, height: 740 }, hasTouch: true, isMobile: true })

  test('各页面不出现横向滚动', async ({ page }) => {
    // 要逐页打开。
    test.setTimeout(240_000)
    await mockTasks(page)
    await page.route('**/api/modules', route => json(route, {
      modules: [{ id: 'user-state', kind: 'service', version: '1', state: 'degraded', healthy: false, last_error: 'connection refused: /run/mediatree/very/long/socket/path/user-state.sock' }],
    }))
    await page.goto('/')
    await expect(page.locator('.home-poster-card').first()).toBeVisible()
    const movie = await findMovie(page, 'Movie [tmdbid=603].mkv')
    const fits = async (name: string) => {
      // 手机模式下内容过宽会把 innerWidth 一起撑大，所以和设定的宽度比。
      const width = await page.evaluate(() => Math.max(document.documentElement.scrollWidth, window.innerWidth))
      expect(width, `${name} 横向溢出`).toBeLessThanOrEqual(page.viewportSize()!.width)
    }
    for (const width of [390, 440, 360]) {
      await page.setViewportSize({ width, height: 740 })
      await page.reload()
      await expect(page.locator('.home-poster-card').first()).toBeVisible()
      await fits(`首页 ${width}`)
    }
    for (const name of ['设置', '登出']) {
      await expect(page.getByRole('button', { name, exact: true })).toBeInViewport({ ratio: 1 })
    }
    await page.getByRole('button', { name: '更多导航，有任务进行中' }).click()
    await page.getByRole('button', { name: '任务 (1)' }).click()
    await expect(page.getByRole('dialog', { name: '任务中心' })).toBeInViewport({ ratio: 1 })
    await page.keyboard.press('Escape')
    for (const tab of ['通用', '媒体库', '刮削器', '数据与更新', '任务中心', '服务状态']) {
      if (tab === '通用') await openSettings(page, tab)
      else await page.getByRole('tab', { name: tab }).click()
      await fits(`设置 ${tab}`)
      const panel = page.locator('.settings-tab-content')
      expect(await panel.evaluate(el => el.scrollWidth - el.clientWidth), `设置 ${tab} 内容溢出`).toBeLessThanOrEqual(0)
      // 被裁掉的部分不会计入滚动宽度。
      const cut = await panel.evaluate(el => {
        const { right } = el.getBoundingClientRect()
        return [...el.querySelectorAll('button, input, select')].filter(item => item.getBoundingClientRect().right > right + 1).length
      })
      expect(cut, `设置 ${tab} 有按钮或输入框被裁掉`).toBe(0)
    }
    for (const url of [`/detail/${movie.id}`, '/browse', '/favorites', '/library-health']) {
      await page.goto(url)
      await page.waitForLoadState('networkidle')
      await fits(url)
    }
    await page.goto(`/detail/${movie.id}`)
    const player = page.locator('.art-video-player')
    await player.hover()
    for (const name of ['setting', 'fullscreen']) {
      const button = player.locator(`.art-control-${name}`)
      await expect(button).toBeVisible()
      const [inner, outer] = [await button.boundingBox(), await player.boundingBox()]
      expect(inner!.x + inner!.width, `播放器的 ${name} 按钮出界`).toBeLessThanOrEqual(outer!.x + outer!.width)
    }
  })
})
