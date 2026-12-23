import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it } from 'vitest'
import { PluginSites } from '../../features/settings/settingsUi'

const text = (hosts?: string[]) =>
  renderToStaticMarkup(createElement(PluginSites, { hosts })).replace(/<[^>]+>/g, '')

it('写明上传的插件会访问哪些网站', () => {
  expect(text(['api.example.com', 'img.example.com']))
    .toBe('可以访问：api.example.com、img.example.com（包括子域名）')
  expect(text([])).toBe('不访问任何网站')
  expect(text()).toBe('')
})
