import { expect, test } from '@playwright/test'
import { callApi, findMovie, openSettings, supports } from './helpers'

test.describe('备份与恢复', { tag: '@backup' }, () => {
  test('下载的数据库备份能上传恢复，恢复后收藏回到备份时的样子', async ({ page }) => {
    test.setTimeout(240_000)
    page.on('dialog', dialog => dialog.accept())
    await page.goto('/')
    const { id } = await findMovie(page, 'SNIS-001')
    const favorites = async () => (await callApi<{ movies: { id: number }[] }>(page, '/favorites')).movies.map(movie => movie.id)
    expect(await favorites()).not.toContain(id)

    await openSettings(page, '数据与更新')
    const downloading = page.waitForEvent('download')
    await page.getByRole('button', { name: '下载数据库备份' }).click()
    const download = await downloading
    expect(download.suggestedFilename()).toMatch(/\.(db|tar\.gz|zip)$/)
    const file = test.info().outputPath(download.suggestedFilename())
    await download.saveAs(file)
    // Python 后端恢复时不清掉旧的 WAL，也不检查上传的文件（DIFF-007、067），以下只有新后端成立。
    if (!await supports(page, '/backups')) return

    await callApi(page, `/movies/${id}/tags`, { method: 'POST', body: { tag: 'favorite' } })
    expect(await favorites()).toContain(id)
    const reloaded = page.waitForEvent('load')
    await page.getByLabel('上传备份恢复').setInputFiles(file)
    await expect(page.getByText('恢复成功，即将刷新页面...')).toBeVisible({ timeout: 60_000 })
    await reloaded
    expect(await favorites()).not.toContain(id)
  })

  test('上传的不是备份时说明原因，数据不变', async ({ page }) => {
    page.on('dialog', dialog => dialog.accept())
    await page.goto('/')
    if (!await supports(page, '/backups')) return
    const { total } = await callApi<{ total: number }>(page, '/movies?limit=1')
    await openSettings(page, '数据与更新')
    await page.getByLabel('上传备份恢复').setInputFiles({ name: 'bad.db', mimeType: 'application/octet-stream', buffer: Buffer.from('not a database') })
    await expect(page.getByText(/^恢复失败：/)).toBeVisible({ timeout: 60_000 })
    expect((await callApi<{ total: number }>(page, '/movies?limit=1')).total).toBe(total)
  })

  test('立即备份后出现在列表里，可以恢复和删除', async ({ page }) => {
    test.setTimeout(240_000)
    page.on('dialog', dialog => dialog.accept())
    await page.goto('/')
    if (!await supports(page, '/backups')) return
    // 下载过的数据库备份在服务器上也留有一份。
    const { backups: before, note } = await callApi<{ backups: unknown[]; note: string }>(page, '/backups')
    await openSettings(page, '数据与更新')
    await expect(page.getByText(note)).toBeVisible()
    await page.getByRole('button', { name: '立即备份' }).click()
    await expect(page.getByText('备份完成', { exact: true })).toBeVisible({ timeout: 60_000 })
    const rows = page.getByRole('list', { name: '服务器上的备份' }).getByRole('listitem')
    await expect(rows).toHaveCount(before.length + 1)

    const reloaded = page.waitForEvent('load')
    await rows.first().getByRole('button', { name: '恢复' }).click()
    await expect(page.getByText('恢复成功，即将刷新页面...')).toBeVisible({ timeout: 60_000 })
    await reloaded

    // 刷新后设置面板仍然开着。
    await page.getByRole('tab', { name: '数据与更新' }).click()
    await rows.first().getByRole('button', { name: '删除' }).click()
    await expect(page.getByText('备份已删除')).toBeVisible()
    await expect(rows).toHaveCount(before.length)
  })
})
