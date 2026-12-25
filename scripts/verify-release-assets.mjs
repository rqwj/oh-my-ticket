// Gate the draft created by this workflow. The platform package is built from the CLI archive.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { pathToFileURL } from 'node:url'

export function verifyAssets(release, tag, releaseId, dshSha256) {
  assert.match(tag, /^v\d+\.\d+\.\d+(?:-[\w.-]+)?$/)
  assert.match(releaseId, /^\d+$/)
  assert.match(dshSha256, /^[0-9a-f]{64}$/)
  assert.equal(release.isDraft, true, 'refusing to modify a public release')
  assert.equal(release.tagName, tag)
  assert.equal(String(release.databaseId), releaseId)
  const version = tag.slice(1)
  const nsh = `Oh.My.Ticket.NSH_${version}_aarch64.app.zip`
  const tauri = `Oh.My.Ticket_${version}_aarch64`
  const dsh = `dsh-oh-my-ticket-${version}.tgz`
  const required = [
    `omt-aarch64-apple-darwin-${tag}.tar.gz`, 'SHA256SUMS',
    tauri + '.app.tar.gz', tauri + '.dmg', nsh, nsh + '.sha256',
    dsh,
  ]
  assert.equal(release.assets.length, required.length, 'unexpected release asset count')
  for (const name of required) {
    const matches = release.assets.filter(asset => asset.name === name)
    assert.equal(matches.length, 1, `missing or duplicate: ${name}`)
    assert.equal(matches[0].state, 'uploaded', name)
    assert.ok(matches[0].size > 0, `empty: ${name}`)
    if (name === dsh) assert.equal(matches[0].digest, 'sha256:' + dshSha256, 'DSH archive mismatch')
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [, , path, tag, id, dshSha256] = process.argv
  verifyAssets(JSON.parse(readFileSync(path, 'utf8')), tag, id, dshSha256)
  console.log('Checked CLI, desktop and DSH uploads for', tag)
}
