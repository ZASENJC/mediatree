// node releaseRecordings.mjs <fixtures/upstream> <输出目录>
// 在录制的刮削响应之外，加上两个虚构的 GitHub 发布，供更新页的 e2e 使用。
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'

const [source, target] = process.argv.slice(2)
const API = 'https://api.github.com/repos/ZASENJC/mediatree/releases'
const file = (version, name) => `https://github.com/ZASENJC/mediatree/releases/download/${version}/${name}`
const sha256 = body => createHash('sha256').update(body).digest('hex')

const archive = 'not really a package'
// 校验值故意不对：安装一定失败，正在运行的版本不受影响。
const broken = { archive: 'mediatree-app-9.9.9.tar.gz', sha256: sha256('something else'), size: archive.length }
const asset = (version, name, size) => ({ name, size, browser_download_url: file(version, name) })
const image = { tag_name: '9.9.10', published_at: '2026-12-20T08:00:00Z', html_url: '', body: '## 新功能\n\n- 需要换镜像的版本', assets: [] }
const appPackage = {
  tag_name: '9.9.9', published_at: '2026-12-10T08:00:00Z', html_url: '', body: '',
  assets: [asset('9.9.9', broken.archive, broken.size), asset('9.9.9', 'mediatree-app-9.9.9.manifest.json', 1)],
}
const responses = {
  [API]: JSON.stringify([image, appPackage]),
  [`${API}/tags/9.9.10`]: JSON.stringify(image),
  [file('9.9.9', broken.archive)]: archive,
  [file('9.9.9', 'mediatree-app-9.9.9.manifest.json')]: JSON.stringify({
    version: '9.9.9', base_api: 1, archives: { 'linux-amd64': broken, 'linux-arm64': broken },
  }),
}

fs.mkdirSync(path.join(target, 'releases'), { recursive: true })
fs.symlinkSync(path.join(path.resolve(source), 'responses'), path.join(target, 'responses'))
const lines = Object.entries(responses).map(([url, body], i) => {
  fs.writeFileSync(path.join(target, 'releases', `${i}`), body)
  return JSON.stringify({ replay_key: `GET ${url}`, status: 200, content_type: 'application/octet-stream', body_path: `releases/${i}`, body_sha256: sha256(body) })
})
const tape = fs.readFileSync(path.join(source, 'tape.jsonl'), 'utf8').trimEnd()
fs.writeFileSync(path.join(target, 'tape.jsonl'), `${tape}\n${lines.join('\n')}\n`)
