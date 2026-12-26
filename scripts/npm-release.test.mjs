import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { load } from 'js-yaml'
import { test } from 'vitest'
import { publishArchive } from './publish-npm.mjs'

const workflow = readFileSync(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8')
const { jobs, on, permissions } = load(workflow)
const publishing = ['npm-platform-packages', 'npm-dsh-plugin']
const commands = job => job.steps.map(step => step.run).join('\n')

test('only the two tag-release publishers can exchange a GitHub identity for npm credentials', () => {
  assert.deepEqual(on, { push: { tags: ['v*'] } })
  assert.deepEqual(permissions, { contents: 'read' })
  assert.deepEqual(new Set(Object.keys(jobs).filter(name =>
    jobs[name].permissions?.['id-token'] === 'write')), new Set(publishing))
  assert.doesNotMatch(workflow, /NPM_TOKEN|NODE_AUTH_TOKEN/)
  for (const name of publishing) {
    const job = jobs[name]
    assert.equal(job.if, "github.repository == 'rqwj/oh-my-ticket'")
    assert.deepEqual(job.permissions, { contents: 'read', 'id-token': 'write' })
    assert.equal(job.steps.find(step => step.uses?.startsWith('actions/checkout@')).with['persist-credentials'], false)
    assert.ok(job.steps.every(step => !step.run?.includes('publish-npm.mjs') || !step.env?.GH_TOKEN))
    const setup = job.steps.find(step => step.uses?.startsWith('actions/setup-node@'))
    assert.equal(setup.with['node-version'], 24)
    assert.equal(setup.with['registry-url'], undefined)
    assert.match(commands(job), /node scripts\/publish-npm\.mjs/)
  }
})

test('release checks precede platform upload and the plugin uses the original GitHub archive', () => {
  const platform = jobs['npm-platform-packages']
  const plugin = jobs['npm-dsh-plugin']
  assert.equal(platform.needs, 'publish-release')
  assert.deepEqual(new Set(plugin.needs), new Set(['npm-platform-packages', 'plugin-asset']))
  assert.match(commands(platform), /-c SHA256SUMS[\s\S]*tar -xzf[\s\S]*npm pack[\s\S]*cmp - [\s\S]*publish-npm\.mjs/)
  assert.match(commands(plugin), /gh release download[\s\S]*shasum -a 256 -c -[\s\S]*cmp - package.json[\s\S]*publish-npm\.mjs/)
})

const release = { name: 'dsh-oh-my-ticket', version: '0.7.1', integrity: 'sha512-test' }
const published = { name: release.name, version: release.version, dist: { integrity: release.integrity } }
const missing = () => new Response('Not found', { status: 404 })

test('a fresh upload is verified, and only the identical version can be reused', async () => {
  let uploads = 0
  const lookup = async () => uploads ? Response.json(published) : missing()
  const upload = () => { uploads++ }
  await publishArchive(release, lookup, upload)
  await publishArchive(release, lookup, upload)
  assert.equal(uploads, 1)
  await assert.rejects(publishArchive({ ...release, integrity: 'sha512-other' }, lookup, upload), /mismatch/)
  assert.equal(uploads, 1)
})

test('npm can process an accepted upload for minutes without a second publish', async () => {
  let elapsed = 0
  let uploads = 0
  const wait = ms => { elapsed += ms }
  const upload = () => { uploads++ }
  const lookup = async () => elapsed >= 180_000 ? Response.json(published) : missing()
  await publishArchive(release, lookup, upload, wait)
  assert.equal(uploads, 1)
  assert.ok(elapsed >= 180_000 && elapsed <= 210_000)
})

test('an absent receipt stops after ten minutes and never retries the upload', async () => {
  let elapsed = 0
  let uploads = 0
  await assert.rejects(publishArchive(release, missing, () => { uploads++ }, ms => { elapsed += ms }),
    /not confirmed/)
  assert.equal(uploads, 1)
  assert.equal(elapsed, 600_000)
})

test('registry errors never authorize uploading, and a bad upload receipt fails the job', async () => {
  let uploads = 0
  const upload = () => { uploads++ }
  for (const status of [401, 403, 429, 503]) {
    await assert.rejects(publishArchive(release, async () => new Response(null, { status }), upload), /registry/)
  }
  assert.equal(uploads, 0)
  const lookup = async () => uploads ? Response.json({ ...published, version: '0.6.5' }) : missing()
  await assert.rejects(publishArchive(release, lookup, upload), /mismatch/)
  assert.equal(uploads, 1)
})

test('a lost upload response leaves an immutable receipt for the next run', async () => {
  let uploads = 0
  const lookup = async () => uploads ? Response.json(published) : missing()
  const upload = () => {
    uploads++
    throw new Error('lost upload response')
  }
  await assert.rejects(publishArchive(release, lookup, upload), /lost upload response/)
  await publishArchive(release, lookup, upload)
  assert.equal(uploads, 1)
})

test('tag publisher verifies archive identity, repository, digest and original upload path', () => {
  const cwd = mkdtempSync(join(tmpdir(), 'omt-publish-'))
  try {
    mkdirSync(join(cwd, 'package'))
    const archive = 'candidate.tgz'
    const script = fileURLToPath(new URL('./publish-npm.mjs', import.meta.url))
    const env = {
      PATH: cwd + ':/usr/bin:/bin',
      GITHUB_REF_NAME: 'v0.7.1', GITHUB_REF_TYPE: 'tag', GITHUB_REPOSITORY: 'rqwj/oh-my-ticket',
    }
    // Record every lookup and npm argument locally, with no inherited credentials.
    writeFileSync(join(cwd, 'npm'), '#!/bin/sh\nprintf "%s\\n" "$@" >> receipt\n', { mode: 0o700 })
    writeFileSync(join(cwd, 'registry.mjs'), `import { appendFileSync, existsSync } from 'node:fs'
globalThis.fetch = async url => {
  appendFileSync('lookups', url + '\\n')
  if (!existsSync('receipt')) return new Response(null, { status: 404 })
  return Response.json(JSON.parse(process.env.EXPECT_RECEIPT))
}`)
    for (const [name, url] of [
      ['dsh-oh-my-ticket', 'https://registry.npmjs.org/dsh-oh-my-ticket/0.7.1'],
      ['@oh-my-ticket/darwin-arm64', 'https://registry.npmjs.org/@oh-my-ticket%2fdarwin-arm64/0.7.1'],
    ]) {
      writeFileSync(join(cwd, 'package/package.json'), JSON.stringify({ name, version: '0.7.1' }))
      execFileSync('tar', ['-czf', archive, 'package/package.json'], { cwd })
      const integrity = 'sha512-' + createHash('sha512').update(readFileSync(join(cwd, archive))).digest('base64')
      const run = (change = {}, target = name) => execFileSync(process.execPath,
        ['--import', './registry.mjs', script, target, archive],
        { cwd, stdio: 'pipe', env: {
          ...env,
          EXPECT_RECEIPT: JSON.stringify({ name, version: '0.7.1', dist: { integrity } }), ...change,
        } })
      for (const bad of [
        { GITHUB_REF_TYPE: 'branch' },
        { GITHUB_REF_NAME: 'x0.7.1' },
        { GITHUB_REF_NAME: 'v0.7.2' },
        { GITHUB_REPOSITORY: 'fork/oh-my-ticket' },
      ]) {
        assert.throws(() => run(bad))
      }
      assert.throws(() => run({}, name.startsWith('@') ? 'dsh-oh-my-ticket' : '@oh-my-ticket/darwin-arm64'))
      const receipt = join(cwd, 'receipt')
      const lookups = join(cwd, 'lookups')
      assert.equal(existsSync(receipt), false)
      assert.equal(existsSync(lookups), false)
      run()
      run()
      assert.deepEqual(readFileSync(lookups, 'utf8').trim().split('\n'), [url, url, url])
      assert.deepEqual(readFileSync(receipt, 'utf8').trim().split('\n'), [
        'publish', archive, '--access=public', '--ignore-scripts', '--registry=https://registry.npmjs.org/',
      ])
      unlinkSync(receipt)
      unlinkSync(lookups)
    }
  } finally {
    rmSync(cwd, { recursive: true, force: true })
  }
}, 15000)
