// @vitest-environment jsdom
import { marked } from 'marked'
import { describe, expect, it } from 'vitest'
import { htmlLabel, trackTooltip } from '../../features/player/subtitles'
import { safeHtml } from '../../features/settings/safeHtml'

const render = (markdown: string) => safeHtml(marked.parse(markdown, { async: false }))

describe('更新日志', () => {
  it('保留排版和 http/https 链接', () => {
    const html = render('## 新功能\n\n- **字幕**：见 [说明](https://example.com/a?b=1&c=2)\n\n| 甲 | 乙 |\n|---|---|\n| `1` | 2 |')
    for (const part of ['<h2>新功能</h2>', '<li><strong>字幕</strong>', '<th>甲</th>', '<code>1</code>']) expect(html).toContain(part)
    expect(html).toContain('<a href="https://example.com/a?b=1&amp;c=2" target="_blank" rel="noopener noreferrer">说明</a>')
  })

  it.each([
    '<script>alert(1)</script>',
    '<img src=x onerror=alert(1)>',
    'a <pre> <img/src/onerror=alert(1)>',
    '<p onclick="alert(1)" style="position:fixed">文字</p>',
    '<svg><a href="javascript:alert(1)"><text>x</text></a></svg>',
    '<iframe src="https://example.com"></iframe>',
    '<form action="https://example.com"><input name="password"></form>',
    '[x](javascript:alert(1))',
    '[x](JaVaScRiPt:alert(1))',
    '<a href="data:text/html,<script>alert(1)</script>">x</a>',
    '<noscript><p title="</noscript><img src=x onerror=alert(1)>">',
    '<math><mtext><table><mglyph><style><img src=x onerror=alert(1)></style></mglyph></table></mtext></math>',
    '![图](https://example.com/a.png)',
  ])('去掉脚本、外部内容和其他链接：%s', markdown => {
    const page = document.createElement('div')
    page.innerHTML = render(markdown)
    expect(page.querySelector('script, img, svg, math, iframe, form, input, style, noscript')).toBeNull()
    for (const element of page.querySelectorAll('*')) expect(element.getAttributeNames()).toEqual([])
  })

  it('去掉标签时保留里面的文字', () => {
    expect(render('<div align="center"><span>说明</span></div>')).toContain('说明')
  })
})

it('字幕轨道名里的标签按文字显示', () => {
  const name = '<img src=x onerror=alert(1)>'
  const page = document.createElement('div')
  page.innerHTML = trackTooltip({ index: 0, source: 'external', name } as Parameters<typeof trackTooltip>[0])
  expect(page.children).toHaveLength(0)
  expect(page.textContent).toBe(name)
  expect(htmlLabel(name).children).toHaveLength(0)
})
