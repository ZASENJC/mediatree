const ALLOWED = new Set((
  'A B BLOCKQUOTE BR CODE DEL DETAILS EM H1 H2 H3 H4 H5 H6 HR I KBD LI OL P PRE STRONG SUMMARY '
  + 'TABLE TBODY TD TH THEAD TR UL'
).split(' '))

/** 外来的 HTML 只留排版标签和 http/https 链接，其余标签去掉、文字保留。 */
export function safeHtml(html: string): string {
  const { body } = new DOMParser().parseFromString(html, 'text/html')
  for (const element of body.querySelectorAll('*')) {
    const href = element.getAttribute('href') ?? ''
    for (const name of element.getAttributeNames()) element.removeAttribute(name)
    if (!ALLOWED.has(element.tagName)) element.replaceWith(...element.childNodes)
    else if (element.tagName === 'A' && /^https?:\/\//i.test(href)) {
      element.setAttribute('href', href)
      element.setAttribute('target', '_blank')
      element.setAttribute('rel', 'noopener noreferrer')
    }
  }
  return body.innerHTML
}
