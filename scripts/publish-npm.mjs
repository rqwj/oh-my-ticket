// Publish immutable release archives. A retry is safe only when the registry
// already serves the same package, version and bytes as this release.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { setTimeout as delay } from 'node:timers/promises'
import { pathToFileURL } from 'node:url'

export async function publishArchive(expected, lookup, upload, wait = delay) {
  const check = async () => {
    const response = await lookup()
    if (!response.ok) {
      await response.body?.cancel()
      if (response.status === 404) return false
      throw new Error('npm registry lookup failed: ' + response.status)
    }
    const { name, version, dist } = await response.json()
    assert.deepEqual({ name, version, integrity: dist?.integrity }, expected, 'npm archive mismatch')
    return true
  }
  if (await check()) return
  await upload()
  // A successful publish can precede registry visibility by several minutes.
  // Check immediately, then poll for up to ten minutes. Never repeat the PUT.
  for (let attempt = 0; attempt <= 20; attempt++) {
    if (attempt) await wait(30_000)
    if (await check()) return
  }
  throw new Error('npm registry has not confirmed this version. Check before retrying.')
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [name, file] = process.argv.slice(2)
  assert(['@oh-my-ticket/darwin-arm64', 'dsh-oh-my-ticket'].includes(name))
  const version = process.env.GITHUB_REF_NAME?.slice(1)
  assert.equal(process.env.GITHUB_REF_TYPE, 'tag')
  assert.equal(process.env.GITHUB_REPOSITORY, 'rqwj/oh-my-ticket')
  assert.match(process.env.GITHUB_REF_NAME, /^v\d+\.\d+\.\d+$/)
  const manifest = JSON.parse(execFileSync('tar', ['-xOf', file, 'package/package.json']))
  assert.equal(manifest.name, name)
  assert.equal(manifest.version, version)
  const hash = createHash('sha512')
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  const integrity = 'sha512-' + hash.digest('base64')
  const registry = 'https://registry.npmjs.org/'
  const url = registry + name.replace('/', '%2f') + '/' + version
  await publishArchive(
    { name, version, integrity },
    () => fetch(url, { redirect: 'error', signal: AbortSignal.timeout(30000) }),
    () => execFileSync('npm', ['publish', file, '--access=public', '--ignore-scripts', '--registry=' + registry],
      { stdio: 'inherit' }),
  )
  console.log('Verified ' + name + '@' + version + ' ' + integrity)
}
